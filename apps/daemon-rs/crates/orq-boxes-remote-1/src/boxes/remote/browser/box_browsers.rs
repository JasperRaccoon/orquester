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
use cdp::ConnectionTransport;
use indexmap::{IndexMap, IndexSet};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxHub, BoxRegistry};
use orq_root_2::browsers::{BrowserChrome, RemoteChromeLauncher};
use rt::abort::{AbortController, AbortSignal};
use rt::events::Subscription;
use rt::json::{Map, Value};
use rt::{Promise, Result, crypto};
use std::cell::RefCell;
use std::rc::Rc;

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
    /// Largest CDP message accepted from a box Chromium. Default [`BOX_CDP_MAX_PAYLOAD`].
    pub cdp_max_payload: Option<i32>,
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
            cdp_max_payload: None,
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

/// The stable per-project hash naming its profile dir and process ids (like the host's profiles).
pub fn project_browser_hash(project_path: &str) -> String {
    let mut hash = crypto::sha256_hex(project_path);
    hash.truncate(16);
    hash
}

/// A CDP transport over `ws` with a message size cap and a handshake deadline (puppeteer's own allows 256 MiB messages and waits on
/// the handshake without one). `handshake_timeout`: ms, 10 s when `None`.
pub async fn connect_bounded_transport(url: &str, max_payload: i32, handshake_timeout: Option<i64>) -> Result<Rc<dyn ConnectionTransport>> {
    todo!()
}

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
    /// In-flight leftover sweeps per box, so a launch waits for one already running.
    sweeping: RefCell<IndexMap<String, Promise<()>>>,
    unsubscribe: RefCell<Vec<Subscription>>,
    stopping: AbortController,
    launch_deadline_ms: i64,
    reconnect_deadline_ms: i64,
    exit_deadline_ms: i64,
    cdp_max_payload: i32,
}
impl BoxBrowsers {
    /// Starts listening: a box back on its link is swept, a destroyed one's Chromiums are closed.
    pub fn new(deps: BoxBrowsersDeps) -> Rc<Self> {
        todo!()
    }

    /// Whether `project_path`'s Browser tab runs Chromium in its box (a Linux project box, an installer wired).
    pub fn runs_in_box(&self, project_path: &str) -> bool {
        todo!()
    }

    /// `BrowserManager`'s seam (a `RemoteChromeResolver`): the launcher of a Linux box project, `None` for the host's Chromium.
    pub fn launcher_for(self: &Rc<Self>, project_path: &str) -> Option<Rc<dyn RemoteChromeLauncher>> {
        todo!()
    }

    /// Stop leftovers in every box linked already (the wiring's attach: boxes that connected before it).
    pub async fn sweep_connected(self: &Rc<Self>) -> Result<()> {
        todo!()
    }

    /// Close every box Chromium (daemon shutdown: before the box links close, so the processes end).
    pub async fn stop(self: &Rc<Self>) {
        todo!()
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
}
