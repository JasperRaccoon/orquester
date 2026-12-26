//! Port of apps/daemon/src/desktops/automation-service.ts
//!
//! Desktop automation for agents: one [`DesktopAutomation`] per running desktop, opened on the first action and closed after 5 idle
//! minutes (unless it owns the clipboard: closing would lose what the agent copied, so it stays open while it does), when the desktop
//! stops or its X connection drops (the next action opens a new one); who controls each desktop's input (`control.rs`, runtime only)
//! with the agent's control lapsing 2 minutes after its last action; the action log (`action_log.rs`); and the kept screenshots
//! (`screenshots.rs`). The manager owns one and delegates to it; the routes reach it through the manager.
//!
//! The screen sequence (`seq`, and a wait's `since`) is the service's, not the engine's: each engine counts from 0, so the service
//! adds a per-desktop base. A reopened engine's base is one past the last number the previous engine could have reported, so a
//! desktop's numbers only rise; and the first base of a daemon run is its start time in microseconds, above any number the run before
//! reached (that would take more than one change per microsecond on average). A `since` from an earlier engine therefore lies before
//! everything the current one saw and counts as changed (it cannot tell what happened meanwhile); a `since` past the current number
//! (none can be) means "from now".
use super::action_log::{DesktopActionLog, DesktopActionLogOptions};
pub use super::automation::screenshot::EncodedDesktopScreenshot;
use super::automation::types::{DesktopAutomation, DesktopAutomationTarget, DesktopCapture, OpenDesktopAutomation, XButton};
use super::errors::DesktopError;
use super::screenshots::{DesktopScreenshotImage, DesktopScreenshotStore};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    DesktopActionEntry, DesktopActionEventPayload, DesktopActionResponse, DesktopControl, DesktopController, DesktopMouseButton, DesktopWindow,
};
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::date::Date;
use rt::time::Timer;
use rt::{LocalBoxFuture, Promise, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Encodes a capture in the image workers (never on the event loop): the capture and `max_size`.
pub type DesktopScreenshotEncoder = Rc<dyn Fn(DesktopCapture, i64) -> LocalBoxFuture<'static, Result<EncodedDesktopScreenshot>>>;

const UNAVAILABLE: &str = "automation engine unavailable";

fn unavailable() -> rt::Error {
    DesktopError::new(503, "DESKTOP_AUTOMATION_UNAVAILABLE", UNAVAILABLE).into()
}

/// The default of a manager built without an engine (the daemon passes `open_desktop_automation`): refuses every action.
pub fn automation_engine_unavailable() -> OpenDesktopAutomation {
    Rc::new(|_| Box::pin(async { Err(unavailable()) }))
}

/// The default of a manager built without an encoder (the daemon passes `encode_desktop_screenshot`): refuses every capture.
pub fn screenshot_encoder_unavailable() -> DesktopScreenshotEncoder {
    Rc::new(|_, _| Box::pin(async { Err(unavailable()) }))
}

/// What the service reads of one desktop (the manager's runtime).
#[derive(Clone)]
pub struct DesktopAutomationDesktop {
    /// How the engine reaches the display; a [`DesktopError`] (409) while it is not running or out of reach.
    pub target: Rc<dyn Fn() -> Result<DesktopAutomationTarget>>,
    /// The tracker's windows now (with their bounds once known).
    pub windows: Rc<dyn Fn() -> Vec<DesktopWindow>>,
}

/// [`DesktopAutomationService::new`]'s options. No callback runs while the service holds a borrow: each may call back into it.
#[derive(Clone)]
pub struct DesktopAutomationServiceOptions {
    pub open: OpenDesktopAutomation,
    pub encode: DesktopScreenshotEncoder,
    pub screenshots: Rc<DesktopScreenshotStore>,
    /// The desktop, or `None` when there is none.
    pub desktop: Rc<dyn Fn(&str) -> Option<DesktopAutomationDesktop>>,
    /// A desktop's control changed (the manager sends `desktop.updated`).
    pub control_changed: Rc<dyn Fn(&str)>,
    /// An action was logged (`desktop.action`).
    pub action_logged: Rc<dyn Fn(DesktopActionEventPayload)>,
    /// How long an unused automation stays open (default 5 min).
    pub idle_close_ms: Option<i64>,
    /// Default: the current time.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// Its `warn`; default the console.
    pub logger: Option<Rc<dyn Logger>>,
}

const IDLE_CLOSE_MS: i64 = 5 * 60_000;
/// How long daemon shutdown waits for the automations' clean-up (the CLI force-exits 3 s into a stop).
const SHUTDOWN_CLOSE_MS: i64 = 1_000;
/// `screenshot: true`: the screen must be still this long after the input, waited for at most [`SETTLE_TIMEOUT_MS`].
const SETTLE_IDLE_MS: i64 = 300;
const SETTLE_TIMEOUT_MS: i64 = 3_000;
const DEFAULT_SCROLL_AMOUNT: i64 = 3;

/// `BUTTONS[button]`.
fn x_button(button: DesktopMouseButton) -> XButton {
    match button {
        DesktopMouseButton::Left => 1,
        DesktopMouseButton::Middle => 2,
        DesktopMouseButton::Right => 3,
    }
}

/// An open engine and its sequence base (TS: the `seqBases` WeakMap; see the module's header).
struct OpenAutomation {
    automation: Rc<dyn DesktopAutomation>,
    seq_base: i64,
}

/// One desktop's runtime state, shared as `Rc` (TS compares it by identity: `Rc::ptr_eq`).
struct DesktopAutomationState {
    automation: RefCell<Option<Rc<OpenAutomation>>>,
    opening: RefCell<Option<Promise<Result<Rc<OpenAutomation>>>>>,
    /// Bumped whenever the automation is let go: an open (or an action) from before is stale.
    epoch: Cell<i64>,
    in_flight: Cell<i64>,
    idle_timer: RefCell<Option<Timer>>,
    control: RefCell<Option<DesktopControl>>,
    lapse_timer: RefCell<Option<Timer>>,
    /// Aborted (and replaced) when the user takes control: input claimed before then stops.
    input_abort: RefCell<AbortController>,
    /// The base the next engine's sequence gets (one past the last one's highest).
    next_seq_base: Cell<i64>,
}

/// The service, shared as `Rc`.
pub struct DesktopAutomationService {
    options: DesktopAutomationServiceOptions,
    states: RefCell<IndexMap<String, Rc<DesktopAutomationState>>>,
    /// The first base of this daemon run: its start in microseconds.
    seq_origin: i64,
    log: DesktopActionLog,
    idle_close_ms: i64,
    now: Rc<dyn Fn() -> Date>,
    logger: Rc<dyn Logger>,
}
impl DesktopAutomationService {
    /// A service without any automation open.
    pub fn new(options: DesktopAutomationServiceOptions) -> Rc<Self> {
        let now = options.now.clone().unwrap_or_else(|| Rc::new(Date::now));
        Rc::new(Self {
            states: RefCell::default(),
            seq_origin: now().ms().unwrap_or(0) * 1_000,
            log: DesktopActionLog::new(DesktopActionLogOptions { now: Some(now.clone()) }),
            idle_close_ms: options.idle_close_ms.unwrap_or(IDLE_CLOSE_MS),
            now,
            logger: options.logger.clone().unwrap_or_else(rt::console::console),
            options,
        })
    }

    /// Who controls the desktop's input now (`None`: nobody).
    pub fn control(&self, desktop_id: &str) -> Option<DesktopControl> {
        self.states.borrow().get(desktop_id).and_then(|state| state.control.borrow().clone())
    }

    /// The desktop's action log, oldest first.
    pub fn entries(&self, desktop_id: &str) -> Vec<DesktopActionEntry> {
        self.log.list(desktop_id)
    }

    /// A kept screenshot's bytes (404 when this desktop kept no such screenshot).
    pub async fn screenshot(&self, desktop_id: &str, screenshot_id: &str) -> Result<DesktopScreenshotImage> {
        todo!()
    }

    /// `PUT control`: take over, give back or clear (`control.rs`); the new control.
    pub fn set_control(self: &Rc<Self>, desktop_id: &str, controller: Option<DesktopController>) -> Option<DesktopControl> {
        todo!()
    }

    /// Run one action (`body`: a `DesktopActionRequest`, validated here). Input claims control for its actor and is refused (409
    /// `DESKTOP_CONTROLLED_BY_USER`) while the user has it; reads always run. Every validated action on a known desktop is logged,
    /// failures included. Every error is a [`DesktopError`]. The action starts on the first poll and then runs to its end even when
    /// this future is dropped (as a JS promise does): only `signal` stops it.
    pub async fn run(self: &Rc<Self>, desktop_id: &str, body: &Value, signal: Option<AbortSignal>) -> Result<DesktopActionResponse> {
        todo!()
    }

    /// The desktop stopped or its display went out of reach: close its automation (control and log stay). It is let go before this
    /// returns; the promise resolves once the close is done (callers that need not wait drop it).
    pub fn release(self: &Rc<Self>, desktop_id: &str) -> Promise<()> {
        todo!()
    }

    /// The desktop closed: its automation, control, log and screenshots go.
    pub async fn forget(self: &Rc<Self>, desktop_id: &str) {
        todo!()
    }

    /// Daemon shutdown: every automation closes, no timer stays. Resolves once the closes are done, so held buttons are released and
    /// borrowed keycodes restored on the X server before the daemon exits; at most [`SHUTDOWN_CLOSE_MS`] (each close gives up on a
    /// silent server by itself, but later than the daemon's own stop deadline).
    pub async fn shutdown(self: &Rc<Self>) {
        todo!()
    }
}
