//! Port of apps/daemon/src/boxes/remote/browser/box-browsers.ts
//!
//! The VM browser: the Browser tab of a project on a LINUX box runs its Chromium inside the box, so the page's `localhost` is the
//! box's and its dev servers need no host forward. Screencast, input, viewports and the picker are `BrowserManager`'s, unchanged:
//! this module only supplies the project's [`BrowserChrome`] (`BrowserManager::set_remote_chrome`). macOS and Windows boxes keep the
//! host Chromium and its dev forwards (`remote/exec/dev_forwards.rs`), and so does every box while no installer is wired.
//!
//! A launch:
//!
//! 1. Chromium in the box comes from the GUI installer (`ensure_browser`, once per box), injected as [`BoxBrowserInstaller`].
//! 2. A detached process (`orq-browser-<project hash>-<n>`) runs it headless with `--remote-debugging-port=0` and a stable
//!    per-project profile under `orq-agent`'s data dir. The port comes from Chromium's own `DevTools listening on ws://…` stderr
//!    line, within a deadline.
//! 3. A host loopback forward (`forward_to_host`) reaches that port; the CDP client connects through it over a socket whose messages
//!    are size-capped, so a box cannot make the daemon buffer without bound.
//! 4. Sandboxing as on the host: sandboxed first, one `--no-sandbox` retry on a sandbox failure (only once the first process is
//!    known to have ended), and `sandboxed: false` reported honestly (directly when the installer says the box cannot sandbox, e.g.
//!    running as root).
//!
//! Trust: the box controls what its Chromium serves and says. Nothing it serves reaches the daemon's origin (`trusted_devtools:
//! false` keeps the DevTools frontend proxy, same-origin with the app and its credential, off VM tabs); what does reach the client
//! (frames, titles, URLs, pick payloads) is data the UI renders as images and text.
//!
//! Lifetime, kill and relaunch, never reattach: the in-box Chromium lives exactly as long as the host's [`BrowserChrome`] for it.
//! Closing it (the project's last tab, daemon shutdown, the box destroyed) ends the process (CDP `Browser.close`, then SIGKILL),
//! releases it and closes the forward; a last tab closed mid-launch aborts the launch, which ends whatever it started. A dropped
//! link disconnects the CDP client at once, so `BrowserManager` evicts the Chromium and the next subscribe relaunches. Whatever a
//! dropped link or a crashed daemon left running in the box is stopped when the box (re)connects and before any launch of the same
//! project (its profile lock would otherwise hand the new Chromium off to the old one): every `orq-browser-*` process this daemon
//! does not own is a leftover.
use async_trait::async_trait;
use cdp::{Browser, ConnectOptions, ConnectionTransport, OnClose, OnMessage, TransportCallbacks};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxDetachSpec, BoxDetachedProcInfo, BoxFsMkdirParams, BoxNoParams, BoxProcReleaseParams, BoxProcSignalParams, box_methods};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxExecOptions, BoxHostForward, BoxHub, BoxProcess, BoxProcessExt, BoxRegistry, ProjectLocation,
};
use orq_config_3::config_pkg::StoredBox;
use orq_root_2::browsers::{BrowserChrome, BrowserError, RemoteChromeLaunchOptions, RemoteChromeLauncher, is_retryable_sandbox_failure};
use rt::abort::{AbortController, AbortSignal};
use rt::events::Subscription;
use rt::json::{Map, Value};
use rt::process::SIGKILL;
use rt::time::set_timeout;
use rt::url::Url;
use rt::{Deferred, Error, Promise, Result, crypto, num, str16};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use ws::{ClientOptions, WebSocket};

/// What the GUI installer (`remote/gui`) hands back for a box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxBrowserRuntime {
    pub chromium_path: String,
    /// The box cannot sandbox Chromium (root, no user namespaces): launch with `--no-sandbox`.
    pub no_sandbox: bool,
}

/// Options of [`BoxBrowserInstaller::ensure_browser`].
#[derive(Clone, Default)]
pub struct BoxEnsureBrowserOptions {
    pub signal: Option<AbortSignal>,
    /// Told each line of the install's output.
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
}

/// The GUI installer's browser half (`BoxGuiInstaller::ensure_browser`). Installs once per box; an install that cannot happen is an
/// error with the code `BOX_GUI_UNAVAILABLE` and a `hint` prop.
#[async_trait(?Send)]
pub trait BoxBrowserInstaller {
    async fn ensure_browser(&self, connection: Rc<dyn BoxConnection>, options: BoxEnsureBrowserOptions) -> Result<BoxBrowserRuntime>;
}

/// `logger.warn(message, meta)`.
pub type BoxBrowsersWarn = Rc<dyn Fn(&str, &Map<String, Value>)>;

/// The constructor argument of [`BoxBrowsers`]: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct BoxBrowsersDeps {
    /// `locate`, `get`, `list` and `on_change` are used.
    pub registry: Rc<dyn BoxRegistry>,
    /// `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    /// Without one, no tab runs in a box: box projects keep the host Chromium and dev forwards.
    pub installer: Option<Rc<dyn BoxBrowserInstaller>>,
    pub logger: Option<BoxBrowsersWarn>,
    /// Deadline for Chromium to announce its debugging endpoint. Default 30 s.
    pub launch_deadline_ms: Option<i64>,
    /// How long a launch waits for a box that is away to (re)connect. Default 30 s.
    pub reconnect_deadline_ms: Option<i64>,
    /// Deadline for a stopping Chromium to exit before it is SIGKILLed (and again after). Default 5 s.
    pub exit_deadline_ms: Option<i64>,
}
impl BoxBrowsersDeps {
    /// The required ones; every other field is `None`.
    pub fn new(registry: Rc<dyn BoxRegistry>, hub: Rc<dyn BoxHub>) -> Self {
        Self {
            registry,
            hub,
            installer: None,
            logger: None,
            launch_deadline_ms: None,
            reconnect_deadline_ms: None,
            exit_deadline_ms: None,
        }
    }
}

/// Every detached Chromium process this module starts has an id with this prefix.
pub const BOX_BROWSER_PROC_PREFIX: &str = "orq-browser-";

/// Largest CDP message from a box Chromium (puppeteer's own socket allows 256 MiB). Frames and pick screenshots are a few MiB at
/// most; a larger message closes the socket, which reads as the browser going away.
pub const BOX_CDP_MAX_PAYLOAD: i32 = 32 * 1024 * 1024;

const DEFAULT_LAUNCH_DEADLINE_MS: i64 = 30_000;
const DEFAULT_RECONNECT_DEADLINE_MS: i64 = 30_000;
const DEFAULT_EXIT_DEADLINE_MS: i64 = 5_000;
const CDP_HANDSHAKE_DEADLINE_MS: i64 = 10_000;
/// How long one CDP call to a box Chromium may take (puppeteer's default is 180 s).
const BOX_PROTOCOL_TIMEOUT_MS: i64 = 60_000;
/// Chromium's stderr kept for a failed launch's message.
const STDERR_TAIL_CHARS: i64 = 2_000;
/// The box's output buffer for a Chromium process. Its stderr is read as it comes; the buffer only absorbs bursts while the link is
/// slow (a viewer that falls behind it ends with an error).
const PROC_BUFFER_BYTES: i64 = 1024 * 1024;
const PROGRESS_MAX_CHARS: i64 = 200;

/// A project box whose Browser tab runs Chromium in the box: the Linux kinds.
fn box_runs_browser(record: &StoredBox) -> bool {
    record.kind == "linux" || record.kind == "linux-gpu"
}

/// The stable per-project hash naming its profile dir and process ids (like the host's profiles).
pub fn project_browser_hash(project_path: &str) -> String {
    let mut hash = crypto::sha256_hex(project_path);
    hash.truncate(16);
    hash
}

/// Chromium's debugging endpoint in its box.
#[derive(Clone)]
struct Endpoint {
    port: u16,
    path: String,
}

/// Port and path of Chromium's `DevTools listening on ws://127.0.0.1:<port>/devtools/browser/<id>` line.
fn parse_devtools_listening(line: &str) -> Option<Endpoint> {
    let found = rt::re!(r"DevTools listening on (ws:\/\/\S+)").exec(line)?;
    let url = Url::parse(found.get(1)?).ok()?;
    let port = url.port().parse().ok().filter(|port| *port > 0)?;
    let path = url.pathname().to_owned();
    path.starts_with("/devtools/browser/").then_some(Endpoint { port, path })
}

/// The argv of a box Chromium (after the binary).
fn box_chromium_args(profile_dir: &str, no_sandbox: bool) -> Vec<String> {
    let user_data_dir = format!("--user-data-dir={profile_dir}");
    let mut args = vec![
        "--headless=new",
        "--remote-debugging-port=0",
        &user_data_dir,
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-dev-shm-usage",
        "--mute-audio",
        // Errors and fatals only (sandbox failures among them): less stderr to carry from the box.
        "--log-level=2",
    ];
    if no_sandbox {
        args.push("--no-sandbox");
    }
    args.push("about:blank");
    args.into_iter().map(str::to_owned).collect()
}

/// A CDP transport over `ws` with a message size cap and a handshake deadline (puppeteer's own allows 256 MiB messages and waits on
/// the handshake without one).
pub async fn connect_bounded_transport(url: &str, max_payload: i32) -> Result<Rc<dyn ConnectionTransport>> {
    let options = ClientOptions {
        per_message_deflate: false.into(),
        allow_synchronous_events: Some(false),
        max_payload: Some(max_payload.into()),
        handshake_timeout: Some(CDP_HANDSHAKE_DEADLINE_MS),
        ..Default::default()
    };
    let ws = WebSocket::new(url, options)?;
    let callbacks = Rc::<TransportCallbacks>::default();
    let to = callbacks.clone();
    ws.on_message(move |data, _| to.message(&rt::stream::text(data)));
    let to = callbacks.clone();
    ws.on_close(move |_, _| to.closed());
    // Before open: the connect fails. After: a close follows (an oversized message is a 1009).
    ws.on_error(|_| {});
    ws.opened().await?;
    Ok(Rc::new(BoundedTransport { ws, callbacks }))
}

/// A [`connect_bounded_transport`].
struct BoundedTransport {
    ws: WebSocket,
    callbacks: Rc<TransportCallbacks>,
}
impl ConnectionTransport for BoundedTransport {
    fn send(&self, message: &str) -> Result<()> {
        if self.ws.is_open() { self.ws.send(message) } else { Ok(()) }
    }
    fn close(&self) {
        self.ws.close();
    }
    fn set_onmessage(&self, f: Option<OnMessage>) {
        self.callbacks.set_onmessage(f);
    }
    fn set_onclose(&self, f: Option<OnClose>) {
        self.callbacks.set_onclose(f);
    }
}

fn is_gui_unavailable(error: &Error) -> bool {
    error.code() == Some("BOX_GUI_UNAVAILABLE")
}

fn is_destroyed(record: Option<&StoredBox>) -> bool {
    record.is_none_or(|record| matches!(record.state.as_str(), "destroyed" | "destroying" | "destroy-failed"))
}

/// A process whose failures are heard ([`observe`]).
#[derive(Clone)]
struct ObservedProcess {
    proc: Rc<dyn BoxProcess>,
    /// Its channel detached or failed: no exit will ever be reported on it.
    unobservable: Rc<Cell<bool>>,
}
impl ObservedProcess {
    /// Mark `proc` unobservable once its channel detaches or fails; `on_error` hears the failure.
    fn observe(proc: Rc<dyn BoxProcess>, on_error: impl Fn(&Error) + 'static) -> Self {
        let unobservable = Rc::new(Cell::new(false));
        let gone = unobservable.clone();
        proc.on_detached(move || gone.set(true));
        let gone = unobservable.clone();
        // Permanent: an unheard "error" event would be an uncaught one.
        proc.on_error(move |error| {
            gone.set(true);
            on_error(error);
        });
        proc.stdin().on_error(|_| {});
        Self { proc, unobservable }
    }

    fn has_exited(&self) -> bool {
        self.proc.exit_code().is_some() || self.proc.signal_code().is_some()
    }

    /// Resolves true once it reports its exit; false at the deadline, or at once when it cannot report one.
    async fn wait_exit(&self, deadline_ms: i64) -> bool {
        if self.has_exited() {
            return true;
        }
        if self.unobservable.get() {
            return false;
        }
        let exited = Deferred::new();
        let done = |value: bool| {
            let exited = exited.clone();
            move || _ = exited.resolve(value)
        };
        let timer = set_timeout(deadline_ms, done(false));
        let (exit, detached, error) = (done(true), done(false), done(false));
        let listening = [self.proc.on_exit(move |_, _| exit()), self.proc.on_detached(detached), self.proc.on_error(move |_| error())];
        let exited = exited.promise().await;
        timer.clear();
        listening.iter().for_each(Subscription::off);
        exited
    }
}

/// `promise`, or `None` once `ms` passed (a deadline on a call that may hang on a dead link).
async fn with_deadline<T: Clone>(promise: Promise<Result<T>>, ms: i64) -> Result<Option<T>> {
    rt::time::timeout(ms, promise).await.transpose()
}

fn browser_error(message: impl Into<String>, status_code: i64) -> Error {
    BrowserError::new(message, status_code).into()
}

fn cancelled() -> Error {
    browser_error("The browser launch was cancelled", 409)
}

/// `promise`, failed as soon as `signal` aborts. The work itself may finish later: its value is then unused, and handed to `dispose`
/// (a socket or forward nobody will close otherwise).
async fn unless_aborted<T: Clone + 'static>(promise: Promise<Result<T>>, signal: &AbortSignal, dispose: impl FnOnce(T) + 'static) -> Result<T> {
    if signal.aborted() {
        rt::spawn(async move {
            if let Ok(late) = promise.await {
                dispose(late);
            }
        })
        .detach();
        return Err(cancelled());
    }
    let settled = Deferred::new();
    let aborted = settled.clone();
    let listener = signal.on_abort(move |_| _ = aborted.reject(cancelled()));
    let (done, signal) = (settled.clone(), signal.clone());
    rt::spawn(async move {
        let result = promise.await;
        signal.off(listener);
        if let Ok(value) = &result
            && signal.aborted()
        {
            dispose(value.clone());
        }
        done.resolve(result);
    })
    .detach();
    settled.promise().await
}

/// A start that failed; `ended` says whether its process is known to be gone (or never ran).
struct StartFailure {
    reason: Error,
    ended: bool,
}

/// What a start has made so far, for its [`BoxBrowsers::teardown`].
#[derive(Clone, Default)]
struct Started {
    proc: Option<ObservedProcess>,
    forward: Option<Rc<dyn BoxHostForward>>,
    browser: Option<Rc<dyn Browser>>,
}

/// What a tracked Chromium does when its channel fails.
type OnFailure = Rc<RefCell<Option<Rc<dyn Fn() -> Promise<()>>>>>;

/// A live box Chromium, as this module tracks it; compared by identity.
struct BoxChrome {
    box_id: String,
    proc_id: String,
    chrome: BrowserChrome,
}

/// The debugging endpoint of a Chromium, in its box.
struct DebugPort {
    box_id: String,
    port: u16,
}

/// One entry of [`BoxBrowsers::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxBrowserInfo {
    pub box_id: String,
    pub proc_id: String,
    /// The host port of the forward to its debugging endpoint.
    pub debug_port: i64,
}

/// The Chromiums the daemon runs in boxes.
pub struct BoxBrowsers {
    deps: BoxBrowsersDeps,
    /// Box id → the Chromiums running in it for this daemon.
    live: RefCell<IndexMap<String, Vec<Rc<BoxChrome>>>>,
    /// Process ids this daemon started and has not finished stopping: never a leftover.
    owned: RefCell<IndexSet<String>>,
    /// Process id → the box port its Chromium's debugging endpoint listens on, from the announcement to the teardown.
    debug_ports: RefCell<IndexMap<String, DebugPort>>,
    /// Closes under way per project hash. A Chromium can close on its own (its channel failed, it crashed) while `BrowserManager`
    /// already relaunches: the new one waits for the old one's end.
    closing_by_project: RefCell<IndexMap<String, Vec<Promise<()>>>>,
    /// Starts under way, until their Chromium is tracked or torn down.
    starting: RefCell<Vec<Promise<()>>>,
    /// In-flight leftover sweeps per box, so a launch waits for one already running.
    sweeping: RefCell<IndexMap<String, Promise<()>>>,
    unsubscribe: RefCell<Vec<Subscription>>,
    stopping: AbortController,
    launch_deadline_ms: i64,
    reconnect_deadline_ms: i64,
    exit_deadline_ms: i64,
}
impl BoxBrowsers {
    /// Starts listening: a box back on its link is swept, a destroyed one's Chromiums are closed.
    pub fn new(deps: BoxBrowsersDeps) -> Rc<Self> {
        let browsers = Rc::new(Self {
            live: RefCell::default(),
            owned: RefCell::default(),
            debug_ports: RefCell::default(),
            closing_by_project: RefCell::default(),
            starting: RefCell::default(),
            sweeping: RefCell::default(),
            unsubscribe: RefCell::default(),
            stopping: AbortController::new(),
            launch_deadline_ms: deps.launch_deadline_ms.unwrap_or(DEFAULT_LAUNCH_DEADLINE_MS),
            reconnect_deadline_ms: deps.reconnect_deadline_ms.unwrap_or(DEFAULT_RECONNECT_DEADLINE_MS),
            exit_deadline_ms: deps.exit_deadline_ms.unwrap_or(DEFAULT_EXIT_DEADLINE_MS),
            deps,
        });
        let this = Rc::downgrade(&browsers);
        // A box back on its link: what a dropped link or a crashed daemon left running there goes.
        let linked = browsers.deps.hub.on_connection_change(Rc::new(move |box_id, connected| {
            if let Some(this) = this.upgrade().filter(|_| connected) {
                this.sweep_box(box_id, BOX_BROWSER_PROC_PREFIX, None).detach();
            }
        }));
        let this = Rc::downgrade(&browsers);
        // A destroyed box: its Chromiums are gone with it; their forwards and pages go now.
        let changed = browsers.deps.registry.on_change(Rc::new(move |box_id| {
            let Some(this) = this.upgrade() else { return };
            if this.deps.registry.get(box_id).is_none_or(|record| record.state == "destroyed") {
                let box_id = box_id.to_owned();
                rt::spawn(async move { this.close_box(&box_id).await }).detach();
            }
        }));
        browsers.unsubscribe.borrow_mut().extend([linked, changed]);
        browsers
    }

    /// Whether `project_path`'s Browser tab runs Chromium in its box (a Linux project box, an installer wired).
    pub fn runs_in_box(&self, project_path: &str) -> bool {
        self.deps.installer.is_some()
            && matches!(self.deps.registry.locate(project_path), ProjectLocation::Box { record, .. } if box_runs_browser(&record))
    }

    /// `BrowserManager`'s seam (a `RemoteChromeResolver`): the launcher of a Linux box project, `None` for the host's Chromium.
    pub fn launcher_for(self: &Rc<Self>, project_path: &str) -> Option<Rc<dyn RemoteChromeLauncher>> {
        let installer = self.deps.installer.clone()?;
        if !self.runs_in_box(project_path) {
            return None;
        }
        Some(Rc::new(BoxChromeLauncher { browsers: self.clone(), installer, project_path: project_path.to_owned() }))
    }

    /// Stop leftovers in every box linked already (the wiring's attach: boxes that connected before it).
    pub async fn sweep_connected(self: &Rc<Self>) -> Result<()> {
        let mut linked = self.deps.registry.list();
        linked.retain(|record| self.deps.hub.get(&record.id).is_some_and(|connection| connection.connected()));
        let sweeps: Vec<_> = linked.iter().map(|record| self.sweep_box(&record.id, BOX_BROWSER_PROC_PREFIX, None)).collect();
        rt::promise::all(sweeps).await?;
        Ok(())
    }

    /// Close every box Chromium (daemon shutdown: before the box links close, so the processes end).
    pub async fn stop(self: &Rc<Self>) {
        self.stopping.abort();
        let unsubscribe = std::mem::take(&mut *self.unsubscribe.borrow_mut());
        unsubscribe.iter().for_each(Subscription::off);
        // A start the abort just cancelled and a close already under way still need the links for their kill.
        let mut ending = self.starting.borrow().clone();
        ending.extend(self.closing_by_project.borrow().values().flatten().cloned());
        let box_ids: Vec<String> = self.live.borrow().keys().cloned().collect();
        let closing = futures::future::join_all(box_ids.iter().map(|box_id| self.close_box(box_id)));
        futures::join!(futures::future::join_all(ending), closing);
    }

    /// The box ports this module's Chromiums listen on (their debugging endpoints): not a dev server, so never offered as one
    /// (`BoxDevForwards`).
    pub fn own_ports(&self, box_id: &str) -> Vec<u16> {
        self.debug_ports.borrow().values().filter(|entry| entry.box_id == box_id).map(|entry| entry.port).collect()
    }

    /// Live box Chromiums, for tests and status.
    pub fn list(&self) -> Vec<BoxBrowserInfo> {
        let live = self.live.borrow();
        let info = |live: &Rc<BoxChrome>| BoxBrowserInfo { box_id: live.box_id.clone(), proc_id: live.proc_id.clone(), debug_port: live.chrome.debug_port };
        live.values().flatten().map(info).collect()
    }

    // launch

    fn warn(&self, message: &str, meta: &[(&str, &str)]) {
        if let Some(warn) = &self.deps.logger {
            warn(message, &meta.iter().map(|(key, value)| ((*key).to_owned(), Value::from(*value))).collect());
        }
    }

    async fn launch(
        self: &Rc<Self>,
        installer: Rc<dyn BoxBrowserInstaller>,
        project_path: &str,
        on_progress: Rc<dyn Fn(&str)>,
        tab_signal: AbortSignal,
    ) -> Result<BrowserChrome> {
        if self.stopping.signal().aborted() {
            return Err(browser_error("The daemon is shutting down", 503));
        }
        let signal = AbortSignal::any(&[tab_signal, self.stopping.signal()]);
        if signal.aborted() {
            return Err(cancelled());
        }
        let ProjectLocation::Box { box_id, record, connection } = self.deps.registry.locate(project_path) else {
            return Err(browser_error("The project is not in a VM", 409));
        };
        if is_destroyed(Some(&record)) {
            return Err(browser_error("The project's VM was destroyed; its browser cannot start.", 409));
        }
        let silenced = signal.clone();
        let progress = Rc::new(move |line: &str| {
            let text = str16::trim(line);
            if !text.is_empty() && !silenced.aborted() {
                on_progress(&str16::slice(text, 0, PROGRESS_MAX_CHARS));
            }
        });
        let connection = match connection.or_else(|| self.deps.hub.get(&box_id)).filter(|connection| connection.connected()) {
            Some(connection) => connection,
            None => {
                // A daemon that just started resubscribes its tabs before the boxes are back on their links (seconds later), and a
                // dropped link is often back as soon: wait for it, bounded.
                progress("Waiting for the VM to connect…");
                self.await_link(&box_id, &signal).await?
            }
        };
        progress("Preparing Chromium in the VM…");
        let installing = {
            let (connection, progress) = (connection.clone(), progress.clone());
            let on_progress: Rc<dyn Fn(&str)> = Rc::new(move |line| progress(&format!("Installing Chromium in the VM: {line}")));
            let options = BoxEnsureBrowserOptions { signal: Some(signal.clone()), on_progress: Some(on_progress) };
            rt::spawn(async move { installer.ensure_browser(connection, options).await })
        };
        // A closed tab does not wait out an install: it is told to stop, and not waited for.
        let runtime = match unless_aborted(installing, &signal, drop).await {
            Ok(runtime) => runtime,
            Err(_) if signal.aborted() => return Err(cancelled()),
            Err(error) if is_gui_unavailable(&error) => {
                let reason = str16::trim(error.message()).trim_end_matches(|c| c == '.' || str16::is_whitespace(c));
                let hint = error.prop("hint").and_then(Value::as_str).map(str16::trim).filter(|hint| !hint.is_empty());
                let hint = hint.map(|hint| format!(" {hint}")).unwrap_or_default();
                return Err(browser_error(format!("Chromium is not available in the VM: {reason}.{hint}"), 409));
            }
            Err(error) => return Err(browser_error(format!("Installing Chromium in the VM failed: {}", error.message()), 500)),
        };

        let hash = project_browser_hash(project_path);
        // A Chromium of this project still running in the box holds its profile: let one that is closing finish, and stop any
        // leftover.
        let closing = self.closing_by_project.borrow().get(&hash).cloned().unwrap_or_default();
        futures::future::join_all(closing).await;
        self.sweep_box(&box_id, &format!("{BOX_BROWSER_PROC_PREFIX}{hash}-"), Some(connection.clone())).await?;
        let profile_dir = format!("{}/browser-profiles/{hash}", connection.sys().data_dir.trim_end_matches('/'));
        let params = BoxFsMkdirParams { path: profile_dir.clone(), recursive: Some(true), mode: Some(0o700) };
        connection.request(box_methods::FsMkdir, params, Default::default()).await?;
        if signal.aborted() {
            return Err(cancelled());
        }

        progress("Starting Chromium in the VM…");
        let start = async |sandboxed| {
            let ended = Deferred::new();
            let run = ended.promise();
            self.starting.borrow_mut().push(run.clone());
            let started = self.start(&connection, &box_id, &hash, &runtime.chromium_path, &profile_dir, sandboxed, &signal).await;
            self.starting.borrow_mut().retain(|start| !start.ptr_eq(&run));
            ended.resolve(());
            started
        };
        let started = match start(!runtime.no_sandbox).await {
            // As on the host: a sandbox that is not usable in the box is the one retryable failure, retried once unsandboxed and
            // flagged (never silently). Only while the link is up and the first process is known to have ended: a link lost
            // mid-connect reads like a crash ("Connection closed"), and a second Chromium beside a live first one would fight it for
            // the profile.
            Err(failure)
                if !runtime.no_sandbox
                    && failure.ended
                    && connection.connected()
                    && !signal.aborted()
                    && is_retryable_sandbox_failure(&failure.reason) =>
            {
                start(false).await
            }
            started => started,
        };
        started.map(|started| started.chrome.clone()).map_err(|failure| failure.reason)
    }

    /// The box's connection once it is on its link; refused at the reconnect deadline or once the box is destroyed.
    async fn await_link(&self, box_id: &str, signal: &AbortSignal) -> Result<Rc<dyn BoxConnection>> {
        let linked: Deferred<Result<Rc<dyn BoxConnection>>> = Deferred::new();
        let check: Rc<dyn Fn()> = {
            let (registry, hub, linked, box_id) = (self.deps.registry.clone(), self.deps.hub.clone(), linked.clone(), box_id.to_owned());
            Rc::new(move || {
                if is_destroyed(registry.get(&box_id).as_deref()) {
                    linked.reject(browser_error("The project's VM was destroyed; its browser cannot start.", 409));
                } else if let Some(connection) = hub.get(&box_id).filter(|connection| connection.connected()) {
                    linked.resolve(Ok(connection));
                }
            })
        };
        let late = linked.clone();
        let timer = set_timeout(self.reconnect_deadline_ms, move || {
            late.reject(browser_error("The project's VM is not connected. Relaunch the browser once it is back.", 409));
        });
        let aborted = linked.clone();
        let listener = signal.on_abort(move |_| _ = aborted.reject(cancelled()));
        let (own, recheck) = (box_id.to_owned(), check.clone());
        let connections = self.deps.hub.on_connection_change(Rc::new(move |id, connected| {
            if id == own && connected {
                recheck();
            }
        }));
        let (own, recheck) = (box_id.to_owned(), check.clone());
        let records = self.deps.registry.on_change(Rc::new(move |id| {
            if id == own {
                recheck();
            }
        }));
        if signal.aborted() {
            linked.reject(cancelled());
        } else {
            check();
        }
        let result = linked.promise().await;
        timer.clear();
        signal.off(listener);
        connections.off();
        records.off();
        result
    }

    /// One Chromium start: the process, its endpoint, the forward, the CDP client, a probe page.
    #[allow(clippy::too_many_arguments, reason = "as in TS")]
    async fn start(
        self: &Rc<Self>,
        connection: &Rc<dyn BoxConnection>,
        box_id: &str,
        hash: &str,
        chromium_path: &str,
        profile_dir: &str,
        sandboxed: bool,
        signal: &AbortSignal,
    ) -> std::result::Result<Rc<BoxChrome>, StartFailure> {
        let proc_id = format!("{BOX_BROWSER_PROC_PREFIX}{hash}-{}", &crypto::random_uuid()[..8]);
        self.owned.borrow_mut().insert(proc_id.clone());
        let mut started = Started::default();
        let mut transport: Option<Rc<dyn ConnectionTransport>> = None;
        // Set once tracked: a channel failure after the launch closes the Chromium.
        let on_failure = OnFailure::default();
        let connected: Result<(Rc<dyn BoxHostForward>, Rc<dyn Browser>)> = async {
            let proc = connection.exec(BoxExecOptions {
                command: chromium_path.to_owned(),
                args: box_chromium_args(profile_dir, !sandboxed),
                detach: Some(BoxDetachSpec { proc_id: proc_id.clone(), buffer_bytes: Some(PROC_BUFFER_BYTES) }),
                ..Default::default()
            })?;
            let (this, own_box, own_proc, failed) = (self.clone(), box_id.to_owned(), proc_id.clone(), on_failure.clone());
            started.proc = Some(ObservedProcess::observe(proc.clone(), move |error| {
                this.warn("box browser: Chromium's channel failed", &[("boxId", &own_box), ("procId", &own_proc), ("error", error.message())]);
                let close = failed.borrow().clone();
                if let Some(close) = close {
                    close().detach();
                }
            }));
            let endpoint = self.await_endpoint(&proc, signal).await?;
            self.debug_ports.borrow_mut().insert(proc_id.clone(), DebugPort { box_id: box_id.to_owned(), port: endpoint.port });
            // Each step gives up as soon as the tab closes: a Chromium that accepts the socket and then never answers would otherwise
            // hold the close for the protocol timeout.
            let link = connection.clone();
            let forwarding = rt::spawn(async move { link.forward_to_host(endpoint.port, Default::default()).await });
            let forward = unless_aborted(forwarding, signal, |late| rt::spawn(async move { late.close().await }).detach()).await?;
            started.forward = Some(forward.clone());
            let url = format!("ws://127.0.0.1:{}{}", forward.host_port(), endpoint.path);
            let connecting = rt::spawn(async move { connect_bounded_transport(&url, BOX_CDP_MAX_PAYLOAD).await });
            let cdp = unless_aborted(connecting, signal, |late| late.close()).await?;
            transport = Some(cdp.clone());
            let options = ConnectOptions {
                transport: Some(cdp),
                default_viewport: None,
                protocol_timeout: Some(BOX_PROTOCOL_TIMEOUT_MS),
                ..Default::default()
            };
            let browser = unless_aborted(rt::spawn(cdp::connect(options)), signal, |late| late.disconnect().detach()).await?;
            started.browser = Some(browser.clone());
            // A present-but-broken sandbox lets the browser start and then aborts the first renderer: make it fail here (as the
            // host's launch does) so the unsandboxed retry can run.
            let probe = unless_aborted(browser.new_page(), signal, drop).await?;
            unless_aborted(probe.close(), signal, drop).await?;
            // The tab closed or the daemon began shutting down meanwhile.
            if signal.aborted() {
                return Err(cancelled());
            }
            Ok((forward, browser))
        }
        .await;
        match connected {
            Ok((forward, browser)) => {
                let chrome = self.track(connection, box_id, hash, &proc_id, started, &forward, &browser, sandboxed, &on_failure);
                on_failure.replace(Some(chrome.chrome.close.clone()));
                Ok(chrome)
            }
            Err(reason) => {
                // A socket the CDP client never took over is closed here; one it did closes with the browser.
                if let (None, Some(transport)) = (&started.browser, transport) {
                    transport.close();
                }
                let ended = self.teardown(connection, &proc_id, started).await;
                Err(StartFailure { reason, ended })
            }
        }
    }

    /// Chromium's debugging endpoint from its stderr, within the launch deadline. Keeps draining after.
    async fn await_endpoint(&self, proc: &Rc<dyn BoxProcess>, signal: &AbortSignal) -> Result<Endpoint> {
        // Nobody reads Chromium's stdout; its stderr is read for the endpoint and kept flowing after (discarded), so neither holds the
        // process back nor falls behind the box's buffer.
        proc.stdout().resume();
        let stderr = proc.stderr();
        if signal.aborted() {
            stderr.resume();
            return Err(cancelled());
        }
        let found: Deferred<Result<Endpoint>> = Deferred::new();
        let tail: Rc<RefCell<String>> = Rc::default();
        let tail_text = {
            let tail = tail.clone();
            move || {
                let tail = tail.borrow();
                let text = str16::trim(&tail);
                if text.is_empty() { String::new() } else { format!(": {}", str16::slice_from(text, -STDERR_TAIL_CHARS)) }
            }
        };
        let (late, late_tail, deadline_ms) = (found.clone(), tail_text.clone(), self.launch_deadline_ms);
        let timer = set_timeout(deadline_ms, move || {
            let seconds = num::round_i64(deadline_ms as f64 / 1000.0).max(1);
            late.reject(browser_error(format!("Chromium in the VM did not expose a debugging endpoint within {seconds} s{}", late_tail()), 500));
        });
        let aborted = found.clone();
        let listener = signal.on_abort(move |_| _ = aborted.reject(cancelled()));
        let (announced, pending) = (found.clone(), RefCell::new(String::new()));
        let data = stderr.on_data(move |chunk| {
            if announced.is_settled() {
                return;
            }
            let text = rt::stream::text(chunk);
            {
                let mut tail = tail.borrow_mut();
                tail.push_str(&text);
                let kept = str16::slice_from(&tail, -STDERR_TAIL_CHARS).into_owned();
                *tail = kept;
            }
            let mut pending = pending.borrow_mut();
            pending.push_str(&text);
            if let Some((lines, rest)) = pending.rsplit_once('\n') {
                if let Some(endpoint) = lines.split('\n').find_map(parse_devtools_listening) {
                    announced.resolve(Ok(endpoint));
                    return;
                }
                *pending = rest.to_owned();
            }
            if str16::len(&pending) > 64 * 1024 {
                *pending = str16::slice_from(&pending, -1024).into_owned();
            }
        });
        let (exited, failed, detached) = (found.clone(), found.clone(), found.clone());
        let listening = [
            data,
            proc.on_exit(move |code, exit_signal| {
                let how = match (exit_signal, code) {
                    (Some(signal), _) => signal.to_owned(),
                    (None, Some(code)) => format!("code {code}"),
                    (None, None) => "code null".to_owned(),
                };
                exited.reject(browser_error(format!("Chromium in the VM exited ({how}) before it was ready{}", tail_text()), 500));
            }),
            proc.on_error(move |error| {
                failed.reject(browser_error(format!("Chromium in the VM could not start: {}", error.message()), 500));
            }),
            proc.on_detached(move || {
                detached.reject(browser_error("The connection to the VM dropped while Chromium was starting.", 409));
            }),
        ];
        let endpoint = found.promise().await;
        timer.clear();
        signal.off(listener);
        listening.iter().for_each(Subscription::off);
        stderr.resume();
        endpoint
    }

    #[allow(clippy::too_many_arguments, reason = "as in TS")]
    fn track(
        self: &Rc<Self>,
        connection: &Rc<dyn BoxConnection>,
        box_id: &str,
        hash: &str,
        proc_id: &str,
        started: Started,
        forward: &Rc<dyn BoxHostForward>,
        browser: &Rc<dyn Browser>,
        sandboxed: bool,
        on_failure: &OnFailure,
    ) -> Rc<BoxChrome> {
        let dropping = browser.clone();
        let status = connection.on_status(Rc::new(move |connected| {
            // A link that drops takes the CDP socket with it: disconnect now (not when TCP notices) so the tabs say so and the next
            // subscribe relaunches.
            if !connected && dropping.connected() {
                dropping.disconnect().detach();
            }
        }));
        let close: Rc<dyn Fn() -> Promise<()>> = {
            let (this, connection, box_id, hash, proc_id) = (self.clone(), connection.clone(), box_id.to_owned(), hash.to_owned(), proc_id.to_owned());
            let (on_failure, closing) = (on_failure.clone(), RefCell::new(None::<Promise<()>>));
            Rc::new(move || {
                if let Some(closing) = &*closing.borrow() {
                    return closing.clone();
                }
                let (browsers, connection, box_id, proc_id) = (this.clone(), connection.clone(), box_id.clone(), proc_id.clone());
                let (started, status, on_failure) = (started.clone(), status.clone(), on_failure.clone());
                let run = rt::spawn(async move {
                    status.off();
                    browsers.forget(&box_id, &proc_id);
                    browsers.teardown(&connection, &proc_id, started).await;
                    // Closed: nothing left for the channel's failure to close.
                    let done = on_failure.take();
                    drop(done);
                });
                closing.replace(Some(run.clone()));
                this.closing_by_project.borrow_mut().entry(hash.clone()).or_default().push(run.clone());
                let (this, hash, ended) = (this.clone(), hash.clone(), run.clone());
                rt::spawn(async move {
                    ended.clone().await;
                    let mut closing = this.closing_by_project.borrow_mut();
                    if let Some(pending) = closing.get_mut(&hash) {
                        pending.retain(|run| !run.ptr_eq(&ended));
                        if pending.is_empty() {
                            closing.shift_remove(&hash);
                        }
                    }
                })
                .detach();
                run
            })
        };
        let (registry, link, own_box) = (self.deps.registry.clone(), connection.clone(), box_id.to_owned());
        let lost_reason: Rc<dyn Fn() -> Option<String>> = Rc::new(move || {
            if registry.get(&own_box).is_none_or(|record| record.state == "destroyed") {
                return Some("The project's VM was destroyed.".into());
            }
            (!link.connected()).then(|| "The connection to the VM dropped. Relaunch once it is back.".into())
        });
        let chrome = Rc::new(BoxChrome {
            box_id: box_id.to_owned(),
            proc_id: proc_id.to_owned(),
            chrome: BrowserChrome {
                browser: browser.clone(),
                sandboxed,
                debug_port: forward.host_port().into(),
                // Its DevTools frontend would come from the box: never onto the daemon's origin.
                trusted_devtools: false,
                close: close.clone(),
                lost_reason: Some(lost_reason),
            },
        });
        // Chromium gone (crash, link dropped, closed): its process, forward and id go too.
        browser.events().disconnected.once(move |()| close().detach());
        self.live.borrow_mut().entry(box_id.to_owned()).or_default().push(chrome.clone());
        chrome
    }

    /// Take a Chromium off the live list.
    fn forget(&self, box_id: &str, proc_id: &str) {
        let mut live = self.live.borrow_mut();
        let Some(chromes) = live.get_mut(box_id) else { return };
        let gone: Vec<_> = chromes.extract_if(.., |chrome| chrome.proc_id == proc_id).collect();
        if chromes.is_empty() {
            live.shift_remove(box_id);
        }
        std::mem::drop(live);
        std::mem::drop(gone);
    }

    /// End a Chromium start in any state: CDP close, the process stopped and released, the forward closed. Answers whether the process
    /// is known to have ended (or never started).
    async fn teardown(&self, connection: &Rc<dyn BoxConnection>, proc_id: &str, started: Started) -> bool {
        let Started { proc, forward, browser } = started;
        let mut ended = proc.is_none();
        let had_browser = browser.is_some();
        if let Some(browser) = browser.filter(|browser| browser.connected()) {
            let _ = with_deadline(browser.close(), self.exit_deadline_ms).await;
        }
        if let Some(proc) = proc.filter(|_| connection.connected()) {
            // Without a browser nothing has asked the process to exit: there is no exit to wait for.
            ended = if had_browser { proc.wait_exit(self.exit_deadline_ms).await } else { proc.has_exited() };
            if !ended && !proc.unobservable.get() && connection.connected() {
                proc.proc.kill(Some(SIGKILL));
                let _ = sigkill(connection, proc_id).await;
                ended = proc.wait_exit(self.exit_deadline_ms).await;
            }
            // Its channel is gone (failed, or detached and the link is back): end it by its id.
            if !ended && proc.unobservable.get() && connection.connected() {
                ended = self.stop_by_id(connection, proc_id).await;
            }
            if ended {
                let _ = release(connection, proc_id).await;
            }
        }
        // Still running in the box (the link was away): no longer ours, so the next sweep stops it.
        self.owned.borrow_mut().shift_remove(proc_id);
        self.debug_ports.borrow_mut().shift_remove(proc_id);
        // A listener's close waits for its open connections; one to a Chromium that is still running (the link was away) may never end,
        // so it gets the same deadline.
        if let Some(forward) = forward {
            let _ = with_deadline(rt::spawn(async move { forward.close().await }), self.exit_deadline_ms).await;
        }
        ended
    }

    async fn close_box(&self, box_id: &str) {
        let chromes = self.live.borrow().get(box_id).cloned().unwrap_or_default();
        let closing: Vec<_> = chromes.iter().map(|chrome| (chrome.chrome.close)()).collect();
        futures::future::join_all(closing).await;
    }

    // leftovers

    /// Stop and release the box's Chromium processes this daemon does not own whose id starts with `prefix` (all of them, or one
    /// project's). With a connection (a launch), a leftover that does not end fails the launch; a reconnect's sweep only logs.
    fn sweep_box(self: &Rc<Self>, box_id: &str, prefix: &str, launching: Option<Rc<dyn BoxConnection>>) -> Promise<Result<()>> {
        let previous = self.sweeping.borrow().get(box_id).cloned();
        let (this, own_box, prefix) = (self.clone(), box_id.to_owned(), prefix.to_owned());
        let run = rt::spawn(async move {
            // `previous.then(…)`: never within this call.
            rt::promise::tick().await;
            if let Some(previous) = previous {
                previous.await;
            }
            this.sweep(&own_box, &prefix, launching).await
        });
        let swept = run.clone();
        let settled = rt::spawn(async move { _ = swept.await });
        self.sweeping.borrow_mut().insert(box_id.to_owned(), settled.clone());
        let (this, box_id) = (self.clone(), box_id.to_owned());
        rt::spawn(async move {
            settled.clone().await;
            let mut sweeping = this.sweeping.borrow_mut();
            if sweeping.get(&box_id).is_some_and(|last| last.ptr_eq(&settled)) {
                sweeping.shift_remove(&box_id);
            }
        })
        .detach();
        run
    }

    async fn sweep(&self, box_id: &str, prefix: &str, launching: Option<Rc<dyn BoxConnection>>) -> Result<()> {
        let launch = launching.is_some();
        let Some(connection) = launching.or_else(|| self.deps.hub.get(box_id)).filter(|connection| connection.connected()) else { return Ok(()) };
        let procs = match list_procs(&connection).await {
            Ok(procs) => procs,
            Err(error) if launch => return Err(browser_error(format!("The VM could not list its processes: {}", error.message()), 409)),
            Err(error) => {
                self.warn("box browser: listing processes failed", &[("boxId", box_id), ("error", error.message())]);
                return Ok(());
            }
        };
        for info in procs {
            if !info.proc_id.starts_with(prefix) || self.owned.borrow().contains(&info.proc_id) {
                continue;
            }
            if info.running && !self.stop_leftover(&connection, &info).await {
                let message = "An earlier Chromium of this project is still running in the VM and could not be stopped.";
                if launch {
                    return Err(browser_error(message, 409));
                }
                self.warn(&format!("box browser: {message}"), &[("boxId", box_id), ("procId", &info.proc_id)]);
                continue;
            }
            let _ = release(&connection, &info.proc_id).await;
        }
        Ok(())
    }

    /// A process this daemon can no longer follow on its own channel: listed, and stopped if it runs.
    async fn stop_by_id(&self, connection: &Rc<dyn BoxConnection>, proc_id: &str) -> bool {
        let Ok(listed) = list_procs(connection).await else { return false };
        match listed.iter().find(|entry| entry.proc_id == proc_id) {
            Some(info) if info.running => self.stop_leftover(connection, info).await,
            _ => true,
        }
    }

    /// SIGKILL a leftover and wait for the box to report its end (on an attach), within the deadline.
    async fn stop_leftover(&self, connection: &Rc<dyn BoxConnection>, info: &BoxDetachedProcInfo) -> bool {
        let viewer = connection.attach(&info.proc_id, info.output_bytes).ok().map(|viewer| {
            viewer.stdout().resume();
            viewer.stderr().resume();
            // Permanent: the viewer may fail (an overrun, the link) after the wait below has settled.
            ObservedProcess::observe(viewer, |_| {})
        });
        let deadline_ms = self.exit_deadline_ms;
        let exited = viewer.clone().map(|viewer| rt::spawn(async move { viewer.wait_exit(deadline_ms).await }));
        if sigkill(connection, &info.proc_id).await.is_err()
            && let Some(viewer) = &viewer
        {
            viewer.proc.kill(Some(SIGKILL));
        }
        if let Some(exited) = exited
            && exited.await
        {
            return true;
        }
        let Ok(listed) = list_procs(connection).await else { return false };
        !listed.iter().any(|entry| entry.proc_id == info.proc_id && entry.running)
    }
}

fn list_procs(connection: &Rc<dyn BoxConnection>) -> impl Future<Output = Result<Vec<BoxDetachedProcInfo>>> {
    connection.request(box_methods::ProcList, BoxNoParams {}, Default::default())
}

fn sigkill(connection: &Rc<dyn BoxConnection>, proc_id: &str) -> impl Future<Output = Result<()>> {
    connection.request(box_methods::ProcSignal, BoxProcSignalParams { proc_id: proc_id.to_owned(), signal: "SIGKILL".into() }, Default::default())
}

fn release(connection: &Rc<dyn BoxConnection>, proc_id: &str) -> impl Future<Output = Result<()>> {
    connection.request(box_methods::ProcRelease, BoxProcReleaseParams { proc_id: proc_id.to_owned() }, Default::default())
}

/// [`BoxBrowsers::launcher_for`]'s answer.
struct BoxChromeLauncher {
    browsers: Rc<BoxBrowsers>,
    installer: Rc<dyn BoxBrowserInstaller>,
    project_path: String,
}
#[async_trait(?Send)]
impl RemoteChromeLauncher for BoxChromeLauncher {
    async fn launch(&self, options: RemoteChromeLaunchOptions) -> Result<BrowserChrome> {
        let (browsers, installer, project_path) = (self.browsers.clone(), self.installer.clone(), self.project_path.clone());
        // To its end, whoever still waits: an abort is what stops it.
        rt::spawn(async move { browsers.launch(installer, &project_path, options.on_progress, options.signal).await }).await
    }
}

#[cfg(test)]
#[path = "box_browsers_test.rs"]
mod box_browsers_test;

#[cfg(test)]
#[path = "box_browsers_integration_test.rs"]
mod box_browsers_integration_test;
