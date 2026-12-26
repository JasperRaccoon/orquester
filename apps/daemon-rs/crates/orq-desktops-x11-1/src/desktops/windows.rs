//! Port of apps/daemon/src/desktops/windows.ts
//!
//! Per-desktop window tracker: an in-daemon X11 client that follows the EWMH client list, titles, WM_CLASS, maximized state,
//! on-screen bounds and the active window, maps each window to the app that owns it, and performs activate / maximize / close
//! through EWMH ClientMessages.

use super::x11::connection::X11Connection;
use async_trait::async_trait;
use orq_api_5::api_pkg::{DesktopSize, DesktopWindow, DesktopWindowAction};
use rt::events::Emitter;
use rt::stream::Duplex;
use rt::{Error, ErrorClass, LocalBoxFuture, Result};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::rc::{Rc, Weak};

/// Map a recorded app process-group id to its app id.
pub type AppForPgid = Rc<dyn Fn(i64) -> Option<String>>;

#[derive(Clone)]
pub struct DesktopWindowTrackerOptions {
    /// X display number (`:<n>`).
    pub display: i64,
    /// The desktop's MIT-MAGIC-COOKIE-1 authority file.
    pub xauthority_path: String,
    pub app_for_pgid: AppForPgid,
    /// The display is on another machine (a VM); absent: this machine's socket, authority file and /proc.
    pub remote: Option<Rc<dyn DesktopWindowTrackerRemote>>,
}

/// How the tracker reaches a display in a VM.
#[async_trait(?Send)]
pub trait DesktopWindowTrackerRemote {
    /// A stream to the display's X socket there.
    async fn connect(&self) -> Result<Duplex>;
    /// The authority file's bytes there.
    async fn read_authority(&self) -> Result<Vec<u8>>;
    /// `/proc` stats there from `pid` up through its ancestors (stopping before pid 1), empty when it is gone.
    async fn proc_chain(&self, pid: i64) -> Result<Vec<ProcStat>>;
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopWindowSnapshot {
    pub windows: Vec<DesktopWindow>,
    pub active_window_id: Option<String>,
}

/// [`DesktopWindowTracker::action`] on a window it does not know. Its JS `name` is plain `Error`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopWindowNotFoundError {
    pub message: String,
}
impl DesktopWindowNotFoundError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for DesktopWindowNotFoundError {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

/// The tracker's events, one emitter each: `tracker.events().change.on(|snapshot| …)`.
#[derive(Clone, Default)]
pub struct DesktopWindowTrackerEvents {
    /// Window list, titles, maximized state, active window or app mapping changed.
    pub change: Emitter<DesktopWindowSnapshot>,
    /// Root window resized (RandR / ExtendedDesktopSize from a viewer).
    pub resize: Emitter<DesktopSize>,
    /// Connection lost for good (after retries) or protocol failure. Without a listener it is dropped.
    pub error: Emitter<Error>,
}

// ---------------------------------------------------------------------------
// Window → app mapping through /proc
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcStat {
    pub ppid: i64,
    pub pgrp: i64,
}

/// Parse `/proc/<pid>/stat`; `comm` may contain spaces and parentheses, so split after the last `)`.
pub fn parse_proc_stat(text: &str) -> Option<ProcStat> {
    let _ = text;
    todo!()
}

/// `/proc/<pid>/stat` of this machine, read synchronously; `None` when it cannot be read.
pub fn read_proc_stat(pid: i64) -> Option<ProcStat> {
    let _ = pid;
    todo!()
}

/// The app owning `pid`: the first of the process's and its ancestors' process groups that `app_for_pgid` recognises, stopping
/// at pid 1. `read_stat` is [`read_proc_stat`] outside tests.
pub fn app_for_pid(pid: i64, app_for_pgid: &dyn Fn(i64) -> Option<String>, read_stat: &dyn Fn(i64) -> Option<ProcStat>) -> Option<String> {
    let _ = (pid, app_for_pgid, read_stat);
    todo!()
}

/// [`app_for_pid`] over an already-read chain of stats (the process first, then its ancestors).
pub fn app_for_proc_chain(chain: &[ProcStat], app_for_pgid: &dyn Fn(i64) -> Option<String>) -> Option<String> {
    let _ = (chain, app_for_pgid);
    todo!()
}

/// A window id as clients see it: `0x…`, lowercase hex.
pub fn format_window_id(id: u32) -> String {
    format!("0x{id:x}")
}

/// The window id [`format_window_id`] writes (either case), or `None`; 0 is no window.
pub fn parse_window_id(value: &str) -> Option<u32> {
    let _ = value;
    todo!()
}

// ---------------------------------------------------------------------------
// Tracker
// ---------------------------------------------------------------------------

/// Opens the tracker's X connection. It is given the tracker, so it can call [`DesktopWindowTracker::open_connection`] itself.
pub type OpenConnection = Rc<dyn Fn(Rc<DesktopWindowTracker>) -> LocalBoxFuture<'static, Result<Rc<X11Connection>>>>;

/// What a TS subclass of the tracker overrides (its `protected` members); tests shorten the reconnect backoff with it.
#[derive(Clone)]
pub struct DesktopWindowTrackerTuning {
    pub reconnect_initial_ms: i64,
    pub reconnect_max_ms: i64,
    pub reconnect_give_up_ms: i64,
    /// Replaces [`DesktopWindowTracker::open_connection`], so tests can reach the raw connection.
    pub open_connection: Option<OpenConnection>,
}
impl Default for DesktopWindowTrackerTuning {
    fn default() -> Self {
        Self { reconnect_initial_ms: 250, reconnect_max_ms: 5_000, reconnect_give_up_ms: 30_000, open_connection: None }
    }
}

/// What the desktop manager uses of a [`DesktopWindowTracker`]; its tests put a fake in its place (`createTracker`).
#[async_trait(?Send)]
pub trait WindowTracker {
    /// `change`, `resize` and `error`.
    fn events(&self) -> &DesktopWindowTrackerEvents;
    /// Connect, authenticate, subscribe to events and read the initial state. Fails if unreachable.
    async fn start(&self) -> Result<()>;
    /// Close the X connection; no more events.
    fn stop(&self);
    /// The windows as last read.
    fn snapshot(&self) -> DesktopWindowSnapshot;
    /// Re-resolve window → app mapping (call after an app launches or exits).
    fn refresh_apps(&self);
    /// Fails with [`DesktopWindowNotFoundError`] for an unknown window id.
    async fn action(&self, window_id: &str, action: DesktopWindowAction) -> Result<()>;
}

/// The tracker of one display. It keeps a `Weak` to itself for its timers and listeners, so its methods take `&self`; hold the
/// `Rc` for as long as it should run.
pub struct DesktopWindowTracker {
    pub options: DesktopWindowTrackerOptions,
    pub tuning: DesktopWindowTrackerTuning,
    events: DesktopWindowTrackerEvents,
    this: Weak<DesktopWindowTracker>,
}

impl DesktopWindowTracker {
    /// `new DesktopWindowTracker(options)`: nothing is opened until [`Self::start`].
    pub fn new(options: DesktopWindowTrackerOptions) -> Rc<Self> {
        Self::with_tuning(options, DesktopWindowTrackerTuning::default())
    }

    /// A tracker with its protected members set, as a TS subclass does.
    pub fn with_tuning(options: DesktopWindowTrackerOptions, tuning: DesktopWindowTrackerTuning) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { options, tuning, events: DesktopWindowTrackerEvents::default(), this: this.clone() })
    }

    /// `change`, `resize` and `error`.
    pub fn events(&self) -> &DesktopWindowTrackerEvents {
        &self.events
    }

    /// Connect, authenticate, subscribe to events and read the initial state. Fails if unreachable, or when already started.
    pub async fn start(&self) -> Result<()> {
        let _ = &self.this;
        todo!()
    }

    /// Close the X connection; no more events.
    pub fn stop(&self) {
        todo!()
    }

    /// The windows as last read, in `_NET_CLIENT_LIST` order.
    pub fn snapshot(&self) -> DesktopWindowSnapshot {
        todo!()
    }

    /// Re-resolve window → app mapping (call after an app launches or exits).
    pub fn refresh_apps(&self) {
        todo!()
    }

    /// Activate, maximize (toggle) or close a window. Fails with [`DesktopWindowNotFoundError`] for an unknown window id.
    pub async fn action(&self, window_id: &str, action: DesktopWindowAction) -> Result<()> {
        let _ = (window_id, action);
        todo!()
    }

    /// Open the X connection, as the tracker does without [`DesktopWindowTrackerTuning::open_connection`].
    pub async fn open_connection(&self) -> Result<Rc<X11Connection>> {
        todo!()
    }
}

#[async_trait(?Send)]
impl WindowTracker for DesktopWindowTracker {
    fn events(&self) -> &DesktopWindowTrackerEvents {
        self.events()
    }
    async fn start(&self) -> Result<()> {
        self.start().await
    }
    fn stop(&self) {
        self.stop();
    }
    fn snapshot(&self) -> DesktopWindowSnapshot {
        self.snapshot()
    }
    fn refresh_apps(&self) {
        self.refresh_apps();
    }
    async fn action(&self, window_id: &str, action: DesktopWindowAction) -> Result<()> {
        self.action(window_id, action).await
    }
}
