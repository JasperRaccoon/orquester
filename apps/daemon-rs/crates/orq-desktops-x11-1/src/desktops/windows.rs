//! Port of apps/daemon/src/desktops/windows.ts
//!
//! Per-desktop window tracker: an in-daemon X11 client that follows the EWMH client list, titles, WM_CLASS, maximized state,
//! on-screen bounds and the active window, maps each window to the app that owns it, and performs activate / maximize / close
//! through EWMH ClientMessages.

use super::x11::connection::{X11ConnectOptions, X11Connection, X11ConnectionClosedError, X11Error, X11MessageTooLargeError, x11_socket_path};
use super::x11::protocol::{
    CreateWindowValues, PropertyEncoding, XEvent, encode_client_message, encode_create_window, event_mask, predefined_atom, property_strings,
    property_uint32s, window_class,
};
use super::x11::xauth::{find_mit_cookie, parse_xauthority, read_xauth_cookie};
use super::x11::xres::XRES_EXTENSION_NAME;
use async_trait::async_trait;
use futures::try_join;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DesktopRect, DesktopSize, DesktopWindow, DesktopWindowAction};
use rt::buffer::{to_latin1, to_utf8};
use rt::events::{Emitter, Subscription};
use rt::stream::Duplex;
use rt::time::{Timer, now_ms, set_timeout};
use rt::{Deferred, Error, ErrorClass, LocalBoxFuture, Promise, Result, json, num, str16};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::Future;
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
    fn class_name(&self) -> Cow<'static, str> {
        "DesktopWindowNotFoundError".into()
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
    let (_, after) = text.rsplit_once(')')?;
    // After ") ": state(3) ppid(4) pgrp(5) …
    let after = str16::slice_from(after, 1);
    let mut fields = after.split(' ').skip(1).map(num::number);
    let (ppid, pgrp) = (fields.next()?, fields.next()?);
    if !num::is_integer(ppid) || !num::is_integer(pgrp) {
        return None;
    }
    Some(ProcStat { ppid: ppid as i64, pgrp: pgrp as i64 })
}

/// `/proc/<pid>/stat` of this machine, read synchronously; `None` when it cannot be read.
pub fn read_proc_stat(pid: i64) -> Option<ProcStat> {
    parse_proc_stat(&rt::fs::sync::read_file_to_string(&format!("/proc/{pid}/stat")).ok()?)
}

const MAX_PROC_DEPTH: usize = 128;

/// The app owning `pid`: the first of the process's and its ancestors' process groups that `app_for_pgid` recognises, stopping
/// at pid 1. `read_stat` is [`read_proc_stat`] outside tests.
pub fn app_for_pid(pid: i64, app_for_pgid: &dyn Fn(i64) -> Option<String>, read_stat: &dyn Fn(i64) -> Option<ProcStat>) -> Option<String> {
    let mut current = pid;
    for _ in 0..MAX_PROC_DEPTH {
        if current <= 1 {
            break;
        }
        let stat = read_stat(current)?;
        if stat.pgrp > 0
            && let Some(app) = app_for_pgid(stat.pgrp)
        {
            return Some(app);
        }
        current = stat.ppid;
    }
    None
}

/// [`app_for_pid`] over an already-read chain of stats (the process first, then its ancestors).
pub fn app_for_proc_chain(chain: &[ProcStat], app_for_pgid: &dyn Fn(i64) -> Option<String>) -> Option<String> {
    chain.iter().take(MAX_PROC_DEPTH).filter(|stat| stat.pgrp > 0).find_map(|stat| app_for_pgid(stat.pgrp))
}

/// A window id as clients see it: `0x…`, lowercase hex.
pub fn format_window_id(id: u32) -> String {
    format!("0x{id:x}")
}

/// The window id [`format_window_id`] writes (either case), or `None`; 0 is no window.
pub fn parse_window_id(value: &str) -> Option<u32> {
    if !rt::re!(r"^0x[0-9a-f]{1,8}$", "i").test(value) {
        return None;
    }
    u32::from_str_radix(value.get(2..)?, 16).ok().filter(|id| *id > 0)
}

// ---------------------------------------------------------------------------
// Tracker
// ---------------------------------------------------------------------------

const ATOM_NAMES: [&str; 10] = [
    "_NET_CLIENT_LIST",
    "_NET_ACTIVE_WINDOW",
    "_NET_WM_NAME",
    "UTF8_STRING",
    "_NET_WM_STATE",
    "_NET_WM_STATE_MAXIMIZED_VERT",
    "_NET_WM_STATE_MAXIMIZED_HORZ",
    "_NET_CLOSE_WINDOW",
    "_NET_WM_PID",
    "_NET_FRAME_EXTENTS",
];
struct Atoms {
    net_client_list: u32,
    net_active_window: u32,
    net_wm_name: u32,
    utf8_string: u32,
    net_wm_state: u32,
    net_wm_state_maximized_vert: u32,
    net_wm_state_maximized_horz: u32,
    net_close_window: u32,
    net_wm_pid: u32,
    net_frame_extents: u32,
}
impl Atoms {
    /// The values in the order of [`ATOM_NAMES`].
    fn new(values: &[u32]) -> Self {
        let at = |i: usize| values.get(i).copied().unwrap_or(0);
        Self {
            net_client_list: at(0),
            net_active_window: at(1),
            net_wm_name: at(2),
            utf8_string: at(3),
            net_wm_state: at(4),
            net_wm_state_maximized_vert: at(5),
            net_wm_state_maximized_horz: at(6),
            net_close_window: at(7),
            net_wm_pid: at(8),
            net_frame_extents: at(9),
        }
    }
}

const ROOT_EVENT_MASK: u32 = event_mask::PROPERTY_CHANGE | event_mask::STRUCTURE_NOTIFY;
/// StructureNotify: ConfigureNotify when the window (or, synthetically from the WM, its frame) moves or resizes.
const CLIENT_EVENT_MASK: u32 = event_mask::PROPERTY_CHANGE | event_mask::STRUCTURE_NOTIFY;
const CLIENT_MESSAGE_MASK: u32 = event_mask::SUBSTRUCTURE_REDIRECT | event_mask::SUBSTRUCTURE_NOTIFY;
/// EWMH source indication: a pager (direct user action), so the WM honours the request.
const SOURCE_PAGER: u32 = 2;
const NET_WM_STATE_TOGGLE: u32 = 2;
const CHANGE_DEBOUNCE_MS: i64 = 16;
/// Titles longer than this are cut off.
const MAX_TITLE_BYTES: i64 = 4096;

struct TrackedWindow {
    id: u32,
    net_wm_name: Option<String>,
    wm_name: Option<String>,
    wm_class: Option<String>,
    maximized: bool,
    xres_pid: Option<i64>,
    net_wm_pid: Option<i64>,
    app_id: Option<String>,
    /// The owning process's /proc chain in the VM, read once per pid (remote displays only).
    chain: Option<Vec<ProcStat>>,
    /// The frame on the root window.
    bounds: DesktopRect,
}
impl TrackedWindow {
    /// XRes gives the owning client's pid; `_NET_WM_PID` is only a fallback when it is unknown.
    fn pid(&self) -> Option<i64> {
        self.xres_pid.or(self.net_wm_pid)
    }
}
type Tracked = Rc<RefCell<TrackedWindow>>;

struct Session {
    conn: Rc<X11Connection>,
    atoms: Atoms,
    /// X-Resource major opcode, or `None` when the server lacks the extension.
    xres: Option<u8>,
}

/// An X error means the window vanished: only anything else is passed on.
fn unless_x11_error(result: Result<()>) -> Result<()> {
    result.or_else(|error| if error.is::<X11Error>() { Ok(()) } else { Err(error) })
}

async fn read_net_wm_name(session: Rc<Session>, id: u32) -> Result<Option<String>> {
    let utf8 = session.atoms.utf8_string;
    let property = session.conn.get_property(id, session.atoms.net_wm_name, Some(utf8), Some(MAX_TITLE_BYTES)).await?;
    Ok(property.filter(|p| p.format == 8 && p.r#type == utf8).map(|p| to_utf8(&p.value)))
}

async fn read_wm_name(session: Rc<Session>, id: u32) -> Result<Option<String>> {
    let property = session.conn.get_property(id, predefined_atom::WM_NAME, None, Some(MAX_TITLE_BYTES)).await?;
    // STRING is Latin-1; UTF8_STRING and anything else (COMPOUND_TEXT) are read as UTF-8, best effort.
    Ok(property.filter(|p| p.format == 8).map(|p| if p.r#type == predefined_atom::STRING { to_latin1(&p.value) } else { to_utf8(&p.value) }))
}

async fn read_wm_class(session: Rc<Session>, id: u32) -> Result<Option<String>> {
    let property = session.conn.get_property(id, predefined_atom::WM_CLASS, None, Some(MAX_TITLE_BYTES)).await?;
    let Some(property) = property.filter(|p| p.format == 8) else { return Ok(None) };
    // The instance, then the class.
    let names = property_strings(&property.value, PropertyEncoding::Latin1);
    Ok([names.get(1), names.first()].into_iter().flatten().find(|name| !name.is_empty()).cloned())
}

async fn read_maximized(session: Rc<Session>, id: u32) -> Result<bool> {
    let atoms = &session.atoms;
    let property = session.conn.get_property(id, atoms.net_wm_state, Some(predefined_atom::ATOM), None).await?;
    let Some(property) = property.filter(|p| p.format == 32) else { return Ok(false) };
    let states = property_uint32s(&property.value);
    Ok(states.contains(&atoms.net_wm_state_maximized_vert) && states.contains(&atoms.net_wm_state_maximized_horz))
}

async fn read_net_wm_pid(session: Rc<Session>, id: u32) -> Result<Option<i64>> {
    let property = session.conn.get_property(id, session.atoms.net_wm_pid, Some(predefined_atom::CARDINAL), None).await?;
    let pid = property.filter(|p| p.format == 32).and_then(|p| property_uint32s(&p.value).first().copied());
    Ok(pid.filter(|pid| *pid > 0).map(i64::from))
}

async fn read_xres_pid(session: Rc<Session>, id: u32) -> Result<Option<i64>> {
    match session.xres {
        None => Ok(None),
        Some(major_opcode) => session.conn.xres_client_pid(major_opcode, id).await,
    }
}

/// The window's frame in root coordinates: the client's root position (TranslateCoordinates) and size (GetGeometry), grown by
/// the WM's `_NET_FRAME_EXTENTS` decorations when it sets them.
async fn read_bounds(session: Rc<Session>, id: u32) -> Result<DesktopRect> {
    let conn = &session.conn;
    let geometry = conn.get_geometry(id);
    let origin = conn.translate_coordinates(id, conn.root(), 0, 0);
    let extents = conn.get_property(id, session.atoms.net_frame_extents, Some(predefined_atom::CARDINAL), None);
    let (geometry, origin, extents) = try_join!(geometry, origin, extents)?;
    let extents = extents.filter(|p| p.format == 32).map(|p| property_uint32s(&p.value)).unwrap_or_default();
    let side = |i: usize| extents.get(i).copied().map_or(0, i64::from);
    let [left, right, top, bottom] = [side(0), side(1), side(2), side(3)];
    Ok(DesktopRect { x: origin.x - left, y: origin.y - top, width: geometry.width + left + right, height: geometry.height + top + bottom })
}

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
    /// See [`DesktopWindowTracker::window_manager`]. A tracker without a display has nothing to wait for.
    async fn window_manager(&self) -> Result<()> {
        Ok(())
    }
}

/// The tracker of one display. It keeps a `Weak` to itself for its timers and listeners, so its methods take `&self`; hold the
/// `Rc` for as long as it should run.
pub struct DesktopWindowTracker {
    pub options: DesktopWindowTrackerOptions,
    pub tuning: DesktopWindowTrackerTuning,
    events: DesktopWindowTrackerEvents,
    this: Weak<DesktopWindowTracker>,
    session: RefCell<Option<Rc<Session>>>,
    windows: RefCell<IndexMap<u32, Tracked>>,
    /// Client windows in `_NET_CLIENT_LIST` order.
    order: RefCell<Vec<u32>>,
    active_window: Cell<u32>,
    size: RefCell<Option<DesktopSize>>,
    started: Cell<bool>,
    stopped: Cell<bool>,
    queue: RefCell<Promise<()>>,
    change_timer: RefCell<Option<Timer>>,
    last_emitted: RefCell<String>,
    reconnect_timer: RefCell<Option<Timer>>,
    disconnected_at: Cell<Option<i64>>,
    reconnect_delay: Cell<i64>,
    /// Windows with a bounds refresh queued and not started: a burst of ConfigureNotify (a drag) reads them once.
    bounds_queued: RefCell<HashSet<u32>>,
}

impl DesktopWindowTracker {
    /// `new DesktopWindowTracker(options)`: nothing is opened until [`Self::start`].
    pub fn new(options: DesktopWindowTrackerOptions) -> Rc<Self> {
        Self::with_tuning(options, DesktopWindowTrackerTuning::default())
    }

    /// A tracker with its protected members set, as a TS subclass does.
    pub fn with_tuning(options: DesktopWindowTrackerOptions, tuning: DesktopWindowTrackerTuning) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            options,
            tuning,
            events: DesktopWindowTrackerEvents::default(),
            this: this.clone(),
            session: RefCell::default(),
            windows: RefCell::default(),
            order: RefCell::default(),
            active_window: Cell::new(0),
            size: RefCell::default(),
            started: Cell::new(false),
            stopped: Cell::new(false),
            queue: RefCell::new(Promise::resolved(())),
            change_timer: RefCell::default(),
            last_emitted: RefCell::default(),
            reconnect_timer: RefCell::default(),
            disconnected_at: Cell::new(None),
            reconnect_delay: Cell::new(0),
            bounds_queued: RefCell::default(),
        })
    }

    /// `change`, `resize` and `error`.
    pub fn events(&self) -> &DesktopWindowTrackerEvents {
        &self.events
    }

    /// Connect, authenticate, subscribe to events and read the initial state. Fails if unreachable, or when already started.
    pub async fn start(&self) -> Result<()> {
        if self.started.replace(true) {
            return Err(Error::new("DesktopWindowTracker already started"));
        }
        let Some(this) = self.this.upgrade() else { return Ok(()) };
        rt::spawn(async move {
            this.clone().connect().await?;
            *this.last_emitted.borrow_mut() = json::stringify(&this.snapshot());
            Ok(())
        })
        .await
    }

    /// Close the X connection; no more events.
    pub fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        for timer in [self.change_timer.take(), self.reconnect_timer.take()].into_iter().flatten() {
            timer.clear();
        }
        let session = self.session.take();
        if let Some(session) = session {
            session.conn.close();
        }
    }

    /// The windows as last read, in `_NET_CLIENT_LIST` order.
    pub fn snapshot(&self) -> DesktopWindowSnapshot {
        let (tracked, order) = (self.windows.borrow(), self.order.borrow());
        let windows = order.iter().filter_map(|id| {
            let w = tracked.get(id)?.borrow();
            Some(DesktopWindow {
                id: format_window_id(*id),
                title: w.net_wm_name.as_ref().or(w.wm_name.as_ref()).cloned().unwrap_or_default(),
                app_id: w.app_id.clone(),
                wm_class: w.wm_class.clone(),
                maximized: w.maximized,
                bounds: Some(w.bounds),
            })
        });
        let active = self.active_window.get();
        DesktopWindowSnapshot { windows: windows.collect(), active_window_id: (active != 0 && tracked.contains_key(&active)).then(|| format_window_id(active)) }
    }

    /// Re-resolve window → app mapping (call after an app launches or exits).
    pub fn refresh_apps(&self) {
        if self.stopped.get() {
            return;
        }
        let windows: Vec<_> = self.windows.borrow().values().cloned().collect();
        for w in &windows {
            self.assign_app(w);
        }
        self.schedule_change();
        // A chain the VM could not answer (a link blip) is asked for again.
        let unread = |w: &Tracked| {
            let w = w.borrow();
            w.chain.is_none() && w.pid().is_some()
        };
        if self.options.remote.is_some()
            && windows.iter().any(unread)
            && let Some(this) = self.this.upgrade()
        {
            self.enqueue(async move {
                let mut at = 0;
                while let Some(w) = this.window_at(at) {
                    at += 1;
                    if w.borrow().chain.is_some() {
                        continue;
                    }
                    this.load_chain(&w).await;
                    this.assign_app(&w);
                }
                this.schedule_change();
                Ok(())
            })
            .detach();
        }
    }

    /// Activate, maximize (toggle) or close a window. Fails with [`DesktopWindowNotFoundError`] for an unknown window id.
    pub async fn action(&self, window_id: &str, action: DesktopWindowAction) -> Result<()> {
        let id = parse_window_id(window_id).filter(|id| self.windows.borrow().contains_key(id));
        let Some(id) = id else { return Err(DesktopWindowNotFoundError::new(format!("Unknown window {window_id}")).into()) };
        let Some(session) = self.session.borrow().clone() else {
            return Err(Error::new(format!("X display :{} is not connected", self.options.display)));
        };
        let Session { conn, atoms, .. } = &*session;
        let message = match action {
            DesktopWindowAction::Activate => encode_client_message(id, atoms.net_active_window, &[SOURCE_PAGER, 0, self.active_window.get(), 0, 0])?,
            DesktopWindowAction::Maximize => encode_client_message(
                id,
                atoms.net_wm_state,
                &[NET_WM_STATE_TOGGLE, atoms.net_wm_state_maximized_vert, atoms.net_wm_state_maximized_horz, SOURCE_PAGER, 0],
            )?,
            DesktopWindowAction::Close => encode_client_message(id, atoms.net_close_window, &[0, SOURCE_PAGER, 0, 0, 0])?,
        };
        conn.send_event(false, conn.root(), CLIENT_MESSAGE_MASK, &message).await
    }

    /// Resolves once the window manager answers, or the connection closes. The caller sets the bound.
    ///
    /// `_NET_SUPPORTING_WM_CHECK` on the root says too little: Openbox sets it before it listens, and a window mapped in the milliseconds
    /// between is not managed until some other event wakes Openbox. It drops a question asked too early the same way and tells nothing of
    /// its own when it begins, so this asks again until there is an answer: `_NET_REQUEST_FRAME_EXTENTS`, for a window that is never mapped.
    pub async fn window_manager(&self) -> Result<()> {
        const ASK_AGAIN_MS: i64 = 25;
        /// Off when dropped: the caller's bound drops this future while it waits.
        struct Listening(Subscription);
        impl Drop for Listening {
            fn drop(&mut self) {
                self.0.off();
            }
        }
        let Some(session) = self.session.borrow().clone() else { return Ok(()) };
        let conn = &session.conn;
        let (ask, extents) = (conn.intern_atom("_NET_REQUEST_FRAME_EXTENTS").await?, conn.intern_atom("_NET_FRAME_EXTENTS").await?);
        let window = conn.allocate_id()?;
        let answered = Deferred::new();
        let (set, closed) = (answered.clone(), answered.clone());
        let _on_event = Listening(conn.events.event.on(move |event| {
            if matches!(event, XEvent::PropertyNotify(event) if (event.window, event.atom) == (window, extents)) {
                set.resolve(());
            }
        }));
        let _on_close = Listening(conn.events.close.on(move |_| _ = closed.resolve(())));
        let values = CreateWindowValues { event_mask: Some(event_mask::PROPERTY_CHANGE), ..Default::default() };
        let rect = DesktopRect { x: -1, y: -1, width: 1, height: 1 };
        conn.request_void(encode_create_window(window, conn.root(), &rect, window_class::INPUT_ONLY, &values)?).await?;
        let question = encode_client_message(window, ask, &[])?;
        while !conn.is_closed() {
            conn.send_event(false, conn.root(), CLIENT_MESSAGE_MASK, &question).await?;
            if rt::time::timeout(ASK_AGAIN_MS, answered.promise()).await.is_some() {
                break;
            }
        }
        Ok(())
    }

    /// Open the X connection, as the tracker does without [`DesktopWindowTrackerTuning::open_connection`].
    pub async fn open_connection(&self) -> Result<Rc<X11Connection>> {
        if let Some(remote) = &self.options.remote {
            let auth = find_mit_cookie(&parse_xauthority(&remote.read_authority().await?)?, self.options.display);
            return X11Connection::handshake(remote.connect().await?, auth.as_ref()).await;
        }
        let auth = read_xauth_cookie(&self.options.xauthority_path, self.options.display).await?;
        X11Connection::connect(X11ConnectOptions { path: x11_socket_path(self.options.display), auth }).await
    }

    async fn connect(self: Rc<Self>) -> Result<()> {
        let conn = match &self.tuning.open_connection {
            Some(open) => open(self.clone()).await?,
            None => self.open_connection().await?,
        };
        if self.stopped.get() {
            conn.close();
            return Ok(());
        }
        // Weak: the connection owns its listeners.
        let (tracker, weak) = (self.this.clone(), Rc::downgrade(&conn));
        conn.events.event.on(move |event| {
            let (Some(this), Some(conn)) = (tracker.upgrade(), weak.upgrade()) else { return };
            if let XEvent::ConfigureNotify(configure) = event
                && configure.window != conn.root()
                && !this.bounds_queued.borrow_mut().insert(configure.window)
            {
                return;
            }
            let run = this.enqueue(this.clone().handle_event(conn.clone(), event.clone()));
            rt::spawn(async move {
                if let Err(error) = run.await {
                    this.on_job_error(&conn, error);
                }
            })
            .detach();
        });
        let (tracker, weak) = (self.this.clone(), Rc::downgrade(&conn));
        conn.events.close.on(move |error| {
            let (Some(this), Some(conn)) = (tracker.upgrade(), weak.upgrade()) else { return };
            // A server that overruns the message cap is a protocol failure: said, then retried (bounded) like any loss.
            if let Some(cause) = error.as_ref().and_then(Error::cause).filter(|cause| cause.is::<X11MessageTooLargeError>())
                && !this.stopped.get()
            {
                this.fail(cause.clone());
            }
            this.on_close(&conn);
        });
        if let Err(error) = self.enqueue(self.clone().initialize(conn.clone())).await {
            conn.close();
            return Err(error);
        }
        if self.stopped.get() {
            conn.close();
        }
        Ok(())
    }

    async fn initialize(self: Rc<Self>, conn: Rc<X11Connection>) -> Result<()> {
        let atoms = rt::promise::all(ATOM_NAMES.iter().map(|name| conn.intern_atom(name))).await?;
        let atoms = Atoms::new(&atoms);
        let extension = conn.query_extension(XRES_EXTENSION_NAME).await?;
        let mut xres = None;
        if extension.present {
            conn.xres_query_version(extension.major_opcode).await?;
            xres = Some(extension.major_opcode);
        }
        conn.select_input(conn.root(), ROOT_EVENT_MASK).await?;
        let geometry = conn.get_geometry(conn.root()).await?;
        if self.stopped.get() {
            return Ok(());
        }
        // The session becomes current only once fully read, so a close before then is the caller's failure to handle (`start`
        // fails, or the reconnect loop retries), not a second reconnect.
        let session = Rc::new(Session { conn: conn.clone(), atoms, xres });
        self.windows.borrow_mut().clear();
        self.order.borrow_mut().clear();
        self.load_client_list(&session).await?;
        self.load_active_window(&session).await?;
        if self.stopped.get() {
            return Ok(());
        }
        *self.session.borrow_mut() = Some(session);
        self.update_size(DesktopSize { width: geometry.width, height: geometry.height });
        // JS runs from the last answer to here, and to the end of `connect`, in microtasks: a `close` always comes later. Here it
        // may already have come, while this session was not the current one, so it is handled now; and the reconnect loop's
        // success is noted here, before any `close` can start a new one.
        self.disconnected_at.set(None);
        if conn.is_closed() {
            self.on_close(&conn);
        }
        Ok(())
    }

    /// Runs `job` once every earlier one has ended, and never before this returns.
    fn enqueue(&self, job: impl Future<Output = Result<()>> + 'static) -> Promise<Result<()>> {
        let previous = self.queue.borrow().clone();
        let run = rt::spawn(async move {
            rt::promise::tick().await;
            previous.await;
            job.await
        });
        let ended = run.clone();
        *self.queue.borrow_mut() = rt::spawn(async move {
            let _ = ended.await;
        });
        run
    }

    fn on_job_error(&self, conn: &X11Connection, error: Error) {
        // A closed connection is handled by `on_close`; X errors mean a window vanished mid-read.
        if self.stopped.get() || conn.is_closed() || error.is::<X11Error>() || error.is::<X11ConnectionClosedError>() {
            return;
        }
        self.fail(error);
    }

    fn window(&self, id: u32) -> Option<Tracked> {
        self.windows.borrow().get(&id).cloned()
    }
    fn window_at(&self, at: usize) -> Option<Tracked> {
        self.windows.borrow().get_index(at).map(|(_, w)| w.clone())
    }

    async fn handle_event(self: Rc<Self>, conn: Rc<X11Connection>, event: XEvent) -> Result<()> {
        // Started (or dropped with its connection): a later ConfigureNotify queues a fresh read.
        if let XEvent::ConfigureNotify(event) = &event {
            self.bounds_queued.borrow_mut().remove(&event.window);
        }
        let session = self.session.borrow().clone();
        let Some(session) = session.filter(|session| !self.stopped.get() && Rc::ptr_eq(&session.conn, &conn)) else { return Ok(()) };
        let atoms = &session.atoms;
        match event {
            XEvent::PropertyNotify(event) if event.window == conn.root() => {
                if event.atom == atoms.net_client_list {
                    self.load_client_list(&session).await?;
                } else if event.atom == atoms.net_active_window {
                    self.load_active_window(&session).await?;
                } else {
                    return Ok(());
                }
            }
            XEvent::PropertyNotify(event) => {
                let Some(w) = self.window(event.window) else { return Ok(()) };
                match self.reload_property(&session, &w, event.atom).await {
                    Ok(false) => return Ok(()),
                    Ok(true) => {}
                    Err(error) => unless_x11_error(Err(error))?,
                }
            }
            XEvent::ConfigureNotify(event) => {
                if event.window == conn.root() {
                    self.update_size(DesktopSize { width: event.width, height: event.height });
                    return Ok(());
                }
                let Some(w) = self.window(event.window) else { return Ok(()) };
                let id = w.borrow().id;
                unless_x11_error(read_bounds(session.clone(), id).await.map(|bounds| w.borrow_mut().bounds = bounds))?;
            }
            XEvent::DestroyNotify(event) => {
                if self.windows.borrow_mut().shift_remove(&event.window).is_none() {
                    return Ok(());
                }
                self.order.borrow_mut().retain(|id| *id != event.window);
            }
            _ => return Ok(()),
        }
        self.schedule_change();
        Ok(())
    }

    /// Reads a changed property of `w` again; false for one the tracker does not follow.
    async fn reload_property(&self, session: &Rc<Session>, w: &Tracked, atom: u32) -> Result<bool> {
        let atoms = &session.atoms;
        let id = w.borrow().id;
        if atom == atoms.net_wm_name {
            let name = read_net_wm_name(session.clone(), id).await?;
            w.borrow_mut().net_wm_name = name;
        } else if atom == predefined_atom::WM_NAME {
            let name = read_wm_name(session.clone(), id).await?;
            w.borrow_mut().wm_name = name;
        } else if atom == predefined_atom::WM_CLASS {
            let class = read_wm_class(session.clone(), id).await?;
            w.borrow_mut().wm_class = class;
        } else if atom == atoms.net_wm_state {
            let maximized = read_maximized(session.clone(), id).await?;
            w.borrow_mut().maximized = maximized;
        } else if atom == atoms.net_frame_extents {
            let bounds = read_bounds(session.clone(), id).await?;
            w.borrow_mut().bounds = bounds;
        } else if atom == atoms.net_wm_pid {
            let pid = read_net_wm_pid(session.clone(), id).await?;
            w.borrow_mut().net_wm_pid = pid;
            self.load_chain(w).await;
            self.assign_app(w);
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    async fn load_client_list(self: &Rc<Self>, session: &Rc<Session>) -> Result<()> {
        let conn = &session.conn;
        let property = conn.get_property(conn.root(), session.atoms.net_client_list, Some(predefined_atom::WINDOW), None).await?;
        let mut ids = property.filter(|p| p.format == 32).map(|p| property_uint32s(&p.value)).unwrap_or_default();
        ids.retain(|id| *id != 0);
        let listed: HashSet<u32> = ids.iter().copied().collect();
        self.windows.borrow_mut().retain(|id, _| listed.contains(id));
        let added: Vec<u32> = ids.iter().copied().filter(|id| !self.windows.borrow().contains_key(id)).collect();
        let loaded = rt::promise::all(added.into_iter().map(|id| self.clone().load_window(session.clone(), id))).await?;
        for w in loaded.into_iter().flatten() {
            let id = w.borrow().id;
            self.windows.borrow_mut().insert(id, w);
        }
        ids.retain(|id| self.windows.borrow().contains_key(id));
        *self.order.borrow_mut() = ids;
        Ok(())
    }

    /// Subscribe to a client window and read its properties; `None` when it vanished meanwhile.
    async fn load_window(self: Rc<Self>, session: Rc<Session>, id: u32) -> Result<Option<Tracked>> {
        match self.read_window(&session, id).await {
            Err(error) if error.is::<X11Error>() => Ok(None),
            loaded => loaded.map(Some),
        }
    }

    async fn read_window(&self, session: &Rc<Session>, id: u32) -> Result<Tracked> {
        session.conn.select_input(id, CLIENT_EVENT_MASK).await?;
        let (net_wm_name, wm_name, wm_class, maximized, net_wm_pid, xres_pid, bounds) = try_join!(
            rt::spawn(read_net_wm_name(session.clone(), id)),
            rt::spawn(read_wm_name(session.clone(), id)),
            rt::spawn(read_wm_class(session.clone(), id)),
            rt::spawn(read_maximized(session.clone(), id)),
            rt::spawn(read_net_wm_pid(session.clone(), id)),
            rt::spawn(read_xres_pid(session.clone(), id)),
            rt::spawn(read_bounds(session.clone(), id)),
        )?;
        let w = TrackedWindow { id, net_wm_name, wm_name, wm_class, maximized, xres_pid, net_wm_pid, app_id: None, chain: None, bounds };
        let w = Rc::new(RefCell::new(w));
        self.load_chain(&w).await;
        self.assign_app(&w);
        Ok(w)
    }

    async fn load_active_window(&self, session: &Session) -> Result<()> {
        let conn = &session.conn;
        let property = conn.get_property(conn.root(), session.atoms.net_active_window, Some(predefined_atom::WINDOW), None).await?;
        let active = property.filter(|p| p.format == 32).and_then(|p| property_uint32s(&p.value).first().copied());
        self.active_window.set(active.unwrap_or(0));
        Ok(())
    }

    fn assign_app(&self, w: &Tracked) {
        let (pid, chain) = {
            let w = w.borrow();
            (w.pid(), w.chain.clone())
        };
        let app_for_pgid = &*self.options.app_for_pgid;
        let app = match pid {
            None => None,
            Some(_) if self.options.remote.is_some() => chain.and_then(|chain| app_for_proc_chain(&chain, app_for_pgid)),
            Some(pid) => app_for_pid(pid, app_for_pgid, &read_proc_stat),
        };
        w.borrow_mut().app_id = app;
    }

    /// Read the owning process's chain in the VM (remote displays only; `None` when it cannot be read).
    async fn load_chain(&self, w: &Tracked) {
        let Some(remote) = &self.options.remote else { return };
        let pid = w.borrow().pid();
        let chain = match pid {
            None => None,
            Some(pid) => remote.proc_chain(pid).await.ok(),
        };
        w.borrow_mut().chain = chain;
    }

    fn update_size(&self, size: DesktopSize) {
        let previous = self.size.replace(Some(size));
        if previous.is_some_and(|previous| previous != size) && !self.stopped.get() {
            self.events.resize.emit(&size);
        }
    }

    fn schedule_change(&self) {
        if self.stopped.get() || self.change_timer.borrow().is_some() {
            return;
        }
        let tracker = self.this.clone();
        let timer = set_timeout(CHANGE_DEBOUNCE_MS, move || {
            let Some(this) = tracker.upgrade() else { return };
            this.change_timer.take();
            if this.stopped.get() {
                return;
            }
            let snapshot = this.snapshot();
            let key = json::stringify(&snapshot);
            if key == *this.last_emitted.borrow() {
                return;
            }
            *this.last_emitted.borrow_mut() = key;
            this.events.change.emit(&snapshot);
        });
        *self.change_timer.borrow_mut() = Some(timer);
    }

    fn on_close(&self, conn: &Rc<X11Connection>) {
        let current = self.session.borrow().as_ref().is_some_and(|session| Rc::ptr_eq(&session.conn, conn));
        if self.stopped.get() || !current {
            return;
        }
        self.session.take();
        self.disconnected_at.set(Some(now_ms()));
        self.reconnect_delay.set(self.tuning.reconnect_initial_ms);
        self.schedule_reconnect();
    }

    fn schedule_reconnect(&self) {
        let Some(disconnected_at) = self.disconnected_at.get().filter(|_| !self.stopped.get()) else { return };
        let elapsed = now_ms() - disconnected_at;
        if elapsed >= self.tuning.reconnect_give_up_ms {
            self.disconnected_at.set(None);
            self.windows.borrow_mut().clear();
            self.order.borrow_mut().clear();
            self.active_window.set(0);
            self.fail(Error::new(format!("Lost the X connection to display :{} and could not reconnect", self.options.display)));
            return;
        }
        let delay = self.reconnect_delay.get().min(self.tuning.reconnect_give_up_ms - elapsed);
        self.reconnect_delay.set((self.reconnect_delay.get() * 2).min(self.tuning.reconnect_max_ms));
        let tracker = self.this.clone();
        let timer = set_timeout(delay, move || {
            let Some(this) = tracker.upgrade() else { return };
            this.reconnect_timer.take();
            rt::spawn(async move {
                if this.clone().connect().await.is_err() {
                    return this.schedule_reconnect();
                }
                if this.stopped.get() {
                    return;
                }
                // `initialize` cleared `disconnected_at`.
                this.schedule_change();
            })
            .detach();
        });
        *self.reconnect_timer.borrow_mut() = Some(timer);
    }

    fn fail(&self, error: Error) {
        if self.stopped.get() {
            return;
        }
        // Without a listener it is dropped.
        self.events.error.emit(&error);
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
    async fn window_manager(&self) -> Result<()> {
        self.window_manager().await
    }
}

#[cfg(test)]
#[path = "windows_test.rs"]
mod windows_test;

#[cfg(test)]
#[path = "windows_integration_test.rs"]
mod windows_integration_test;
