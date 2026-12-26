//! Port of apps/daemon/src/desktops/voxl-streams.ts
//!
//! The voxl process of each running `voxl` desktop (spec 2026-11-10 §5, R4.3/R4.9).
//!
//! voxl costs CPU whenever the screen changes, viewers or not, so it runs only while someone watches: the first relay viewer starts it (as
//! the `voxl` window of the desktop's tmux service session, torn down with the desktop), the last one leaving stops it after a grace period (a
//! reconnect within it is instant). Readiness is voxl's listen line in its log (watched, never polled) confirmed by one `/healthz`; its exit
//! lands in `voxl.exit`, also watched. A voxl that fails to start or exits on its own never touches the desktop: its stream turns
//! `unavailable` (viewers use RFB) with the reason, and turns `ready` again after a cooldown (30 s) so the next viewer may try again. A crash
//! loop is cut short: after 3 failures within 5 minutes it stays `unavailable` until asked again (PATCH `video: voxl` probes again at once) or
//! the desktop restarts.
//!
//! The summary's state: `ready` = viewers may connect (whether or not voxl runs right now), `unavailable` = use RFB. After a daemon restart a
//! voxl still running is adopted (port and password are in its env file), else whatever is left of it is stopped.
//!
//! Keymap: voxl reads the X keymap once, at its start, and binds keysyms it lacks onto spare keycodes from its own list; the automation engine
//! re-reads the keymap on every MappingNotify and prefers spare keycodes outside voxl's list (engine.rs), so neither overwrites the other's
//! bindings. One voxl per desktop at most (a second would wipe the first one's scratch bindings).
use super::desktop_host::{DesktopHost, DesktopWatch};
use super::host_env::DesktopLayout;
use indexmap::IndexMap;
use orq_api_5::api_pkg::DesktopVoxlStream;
use rt::console::Logger;
use rt::stream::Duplex;
use rt::time::Timer;
use rt::{ErrorClass, LocalBoxFuture, Promise, Result};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// What the streams need of a running desktop.
#[derive(Clone)]
pub struct VoxlDesktop {
    pub id: String,
    pub machine: Rc<dyn DesktopHost>,
    pub layout: DesktopLayout,
    pub display: i64,
    /// Its tmux service session.
    pub session: String,
}

/// One viewer's hold on a running voxl: how the relay reaches it. Call `release` once the viewer left (idempotent; dropping the lease does not
/// release it).
#[derive(Clone)]
pub struct VoxlLease {
    pub port: u16,
    pub password: String,
    pub connect: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Duplex>>>,
    pub release: Rc<dyn Fn()>,
}

/// Gets a viewer its [`VoxlLease`] (started for it, or shared); fails with a [`VoxlUnavailableError`].
pub type AcquireVoxl = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<VoxlLease>>>;

/// Why a viewer cannot have voxl (the relay closes with it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoxlUnavailableError {
    pub message: String,
}
impl VoxlUnavailableError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for VoxlUnavailableError {
    fn name(&self) -> Cow<'static, str> {
        "VoxlUnavailableError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

struct VoxlProcess {
    port: u16,
    password: String,
    exit_watch: RefCell<Option<Rc<dyn DesktopWatch>>>,
    /// Its stop was asked for: its exit is no news.
    stopping: Cell<bool>,
}

/// One desktop's stream, shared as `Rc` (TS compares it by identity).
struct Entry {
    desktop: VoxlDesktop,
    state: RefCell<DesktopVoxlStream>,
    binary: RefCell<Option<String>>,
    proc: RefCell<Option<Rc<VoxlProcess>>>,
    starting: RefCell<Option<Promise<Result<Rc<VoxlProcess>>>>>,
    /// The check for the machine's voxl while the state is `starting` (a viewer waits for it).
    probing: RefCell<Option<Promise<()>>>,
    viewers: Cell<i64>,
    idle_timer: RefCell<Option<Timer>>,
    /// Turns an `unavailable` stream back to `ready` after a failure.
    retry_timer: RefCell<Option<Timer>>,
    /// When voxl failed to start or exited on its own, within the last [`FAILURE_WINDOW_MS`].
    failures: RefCell<Vec<i64>>,
    /// Bumped when the desktop goes or switches away: work of an older attach is dropped.
    epoch: Cell<i64>,
}

/// [`DesktopVoxlStreams::new`]'s options. No callback runs while the streams hold a borrow.
#[derive(Clone)]
pub struct DesktopVoxlStreamsOptions {
    /// A desktop's stream state changed (the manager emits `updated`).
    pub changed: Rc<dyn Fn(&str)>,
    /// Its `warn`.
    pub logger: Rc<dyn Logger>,
    /// How long voxl has to print its listen line (default 15 s).
    pub ready_timeout_ms: Option<i64>,
    /// SIGTERM → SIGKILL grace when stopping it (default 5 s).
    pub stop_grace_ms: Option<i64>,
    /// How long voxl keeps running after its last viewer left (default 30 s).
    pub idle_stop_ms: Option<i64>,
}

/// Options of [`DesktopVoxlStreams::attach`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VoxlAttachOptions {
    /// Daemon restart: a voxl still running from before is taken over, anything else left of one is stopped.
    pub adopt: bool,
}

/// Options of [`DesktopVoxlStreams::detach`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VoxlDetachOptions {
    /// Stop a running voxl too (a switch); a teardown leaves that to the session's end.
    pub kill: bool,
}

const READY_TIMEOUT_MS: i64 = 15_000;
const STOP_GRACE_MS: i64 = 5_000;
const IDLE_STOP_MS: i64 = 30_000;
/// How long a stream stays `unavailable` after voxl failed before the next viewer may try again.
const RETRY_AFTER_MS: i64 = 30_000;
/// How long a viewer waits for voxl in all (its check, its start). The relay adds at most its 10 s upstream handshake (ws_routes.rs); together
/// they stay below the browser client's 45 s wait for voxl's `hello` (packages/ui …/stream/voxl/connection.ts), so the relay answers first.
const ACQUIRE_TIMEOUT_MS: i64 = 30_000;
/// This many voxl failures within [`FAILURE_WINDOW_MS`] stop the automatic retries.
const MAX_FAILURES: usize = 3;
const FAILURE_WINDOW_MS: i64 = 5 * 60_000;
const HEALTHZ_TIMEOUT_MS: i64 = 5_000;
const LOG_TAIL_BYTES: i64 = 16 * 1024;

/// The voxl streams of the running desktops. It keeps a `Weak` to itself for its timers and watches, so its methods take `&self`; what they
/// start runs on even when the returned promise is dropped.
pub struct DesktopVoxlStreams {
    options: DesktopVoxlStreamsOptions,
    this: Weak<DesktopVoxlStreams>,
    entries: RefCell<IndexMap<String, Rc<Entry>>>,
    ready_timeout_ms: i64,
    stop_grace_ms: i64,
    idle_stop_ms: i64,
}
impl DesktopVoxlStreams {
    /// Streams that follow no desktop yet.
    pub fn new(options: DesktopVoxlStreamsOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            entries: RefCell::default(),
            ready_timeout_ms: options.ready_timeout_ms.unwrap_or(READY_TIMEOUT_MS),
            stop_grace_ms: options.stop_grace_ms.unwrap_or(STOP_GRACE_MS),
            idle_stop_ms: options.idle_stop_ms.unwrap_or(IDLE_STOP_MS),
            options,
        })
    }

    /// The stream state of a desktop the streams follow, else `None`.
    pub fn state(&self, desktop_id: &str) -> Option<DesktopVoxlStream> {
        let entries = self.entries.borrow();
        entries.get(desktop_id).map(|entry| entry.state.borrow().clone())
    }

    /// A desktop now runs with `video: voxl`: find its machine's voxl (state `ready`, or `unavailable` with the reason). `changed` is called
    /// before this returns (state `starting`). Never fails.
    pub fn attach(&self, desktop: VoxlDesktop, options: VoxlAttachOptions) -> Promise<()> {
        todo!()
    }

    /// The desktop stops streaming with voxl (switched to RFB, stopped, gone); it is forgotten before this returns. Its viewers' relays close.
    pub fn detach(&self, desktop_id: &str, options: VoxlDetachOptions) -> Promise<Result<()>> {
        todo!()
    }

    /// A viewer wants voxl: the running one, or a new one started for it (concurrent viewers share one start); while the machine's voxl is
    /// still being looked for, it waits for that. Fails with a [`VoxlUnavailableError`] when voxl cannot run (the state says why), or when it
    /// is not ready within the acquire budget (a start still under way goes on for the next viewer).
    pub fn acquire(&self, desktop_id: &str) -> Promise<Result<VoxlLease>> {
        todo!()
    }

    /// Daemon shutdown: timers and watches only; a running voxl keeps running (the next boot adopts or stops it).
    pub fn shutdown(&self) {
        todo!()
    }
}
