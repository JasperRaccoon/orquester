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
use super::action_log::{
    DesktopActionDraft, DesktopActionFacts, DesktopActionLog, DesktopActionLogOptions, DesktopActionWaitFacts, action_summary, failed_action_summary,
    logged_text,
};
use super::action_request::{DESKTOP_INVALID_ARGUMENT_CODE, parse_desktop_action_request};
use super::automation::keys::{keysyms_for_text, parse_combo};
pub use super::automation::screenshot::EncodedDesktopScreenshot;
use super::automation::types::{
    DesktopAutomation, DesktopAutomationError, DesktopAutomationErrorCode, DesktopAutomationTarget, DesktopCapture, DesktopWaitOptions, DesktopWaitResult,
    OpenDesktopAutomation, XButton,
};
use super::control::{agent_input_control, requested_control, same_actor};
use super::errors::DesktopError;
use super::screenshots::{DesktopScreenshotFacts, DesktopScreenshotImage, DesktopScreenshotStore};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    DESKTOP_AGENT_CONTROL_LAPSE_MS, DESKTOP_CONTROLLED_BY_USER_CODE, DESKTOP_IDLE_DEFAULT_MS, DESKTOP_NOT_RUNNING_CODE, DESKTOP_RESIZED_CODE,
    DESKTOP_SCREENSHOT_DEFAULT_MAX, DESKTOP_WAIT_DEFAULT_TIMEOUT_MS, DesktopActionEntry, DesktopActionEventPayload, DesktopActionKind, DesktopActionRequest,
    DesktopActionResponse, DesktopActionScreenshot, DesktopControl, DesktopController, DesktopMouseButton, DesktopPoint, DesktopRect, DesktopScreenshotInfo,
    DesktopSize, DesktopWaitFor, DesktopWindow, is_read_only_desktop_action,
};
use orq_devices_2::devices::image_pool::ImagePoolBusyError;
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::date::Date;
use rt::num::round_i64;
use rt::time::{Timer, now_ms, set_timeout};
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

impl DesktopAutomationState {
    fn clear(timer: &RefCell<Option<Timer>>) {
        if let Some(timer) = timer.take() {
            timer.clear();
        }
    }
    fn controller(&self) -> Option<DesktopController> {
        self.control.borrow().as_ref().map(|control| control.controller)
    }
    /// An engine let go: the next one's numbers start past every number it could have reported.
    fn retire_seq(&self, open: &OpenAutomation) {
        self.next_seq_base.set(self.next_seq_base.get().max(open.seq_base + open.automation.seq() + 1));
    }
}

/// What one action did, before it is logged.
struct ActionOutcome {
    facts: DesktopActionFacts,
    screenshot: Option<DesktopActionScreenshot>,
    /// In the engine's numbers.
    seq: Option<i64>,
    cursor: Option<DesktopPoint>,
    wait: Option<DesktopWaitResult>,
    text: Option<String>,
}
impl ActionOutcome {
    fn new(facts: DesktopActionFacts) -> Self {
        Self { facts, screenshot: None, seq: None, cursor: None, wait: None, text: None }
    }
    fn with_shot(self, shot: TakenScreenshot) -> Self {
        Self { screenshot: Some(shot.screenshot), seq: Some(shot.seq), cursor: Some(shot.cursor), ..self }
    }
}

/// The response's screenshot and what its capture observed.
struct TakenScreenshot {
    screenshot: DesktopActionScreenshot,
    seq: i64,
    cursor: DesktopPoint,
}

/// What one action runs with.
struct ActionRun<'a> {
    desktop_id: &'a str,
    state: &'a Rc<DesktopAutomationState>,
    epoch: i64,
    open: &'a OpenAutomation,
    desktop: &'a DesktopAutomationDesktop,
    request: &'a DesktopActionRequest,
    signal: Option<&'a AbortSignal>,
}

/// A claimed input's signal. TS `AbortSignal.any`, whose sources forget it once nothing uses it; here they do when this goes: the
/// desktop's own outlives the action by as long as no user takes over.
struct InputClaim {
    signal: AbortSignal,
    sources: Vec<(AbortSignal, u64)>,
}
impl InputClaim {
    /// Aborts with the first of `sources` that does.
    fn any(sources: Vec<AbortSignal>) -> Self {
        let stop = AbortController::new();
        if let Some(reason) = sources.iter().find_map(AbortSignal::reason) {
            stop.abort_with(reason);
            return Self { signal: stop.signal(), sources: vec![] };
        }
        let follow = |source: AbortSignal| {
            let stop = stop.clone();
            let listener = source.on_abort(move |reason| stop.abort_with(reason.clone()));
            (source, listener)
        };
        let sources = sources.into_iter().map(follow).collect();
        Self { signal: stop.signal(), sources }
    }
    fn signal(&self) -> Option<AbortSignal> {
        Some(self.signal.clone())
    }
}
impl Drop for InputClaim {
    fn drop(&mut self) {
        for (source, listener) in &self.sources {
            source.off(*listener);
        }
    }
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
        self.options.screenshots.read(desktop_id, screenshot_id).await.ok_or_else(|| screenshot_not_found().into())
    }

    /// `PUT control`: take over, give back or clear (`control.rs`); the new control.
    pub fn set_control(self: &Rc<Self>, desktop_id: &str, controller: Option<DesktopController>) -> Option<DesktopControl> {
        let state = self.state(desktop_id);
        let held = state.control.borrow().clone();
        self.change_control(desktop_id, &state, requested_control(held.as_ref(), controller, &self.now_iso()));
        state.control.borrow().clone()
    }

    /// Run one action (`body`: a `DesktopActionRequest`, validated here). Input claims control for its actor and is refused (409
    /// `DESKTOP_CONTROLLED_BY_USER`) while the user has it; reads always run. Every validated action on a known desktop is logged,
    /// failures included. Every error is a [`DesktopError`]. The action starts on the first poll and then runs to its end even when
    /// this future is dropped (as a JS promise does): only `signal` stops it.
    pub async fn run(self: &Rc<Self>, desktop_id: &str, body: &Value, signal: Option<AbortSignal>) -> Result<DesktopActionResponse> {
        let request = parse_desktop_action_request(body)?;
        check_keys(&request)?;
        let Some(desktop) = (self.options.desktop)(desktop_id) else { return Err(DesktopError::new(404, "DESKTOP_NOT_FOUND", "No such desktop.").into()) };
        let (this, desktop_id) = (self.clone(), desktop_id.to_owned());
        rt::spawn(async move { this.run_request(&desktop_id, &request, &desktop, signal.as_ref()).await }).await
    }

    async fn run_request(
        self: &Rc<Self>,
        desktop_id: &str,
        request: &DesktopActionRequest,
        desktop: &DesktopAutomationDesktop,
        signal: Option<&AbortSignal>,
    ) -> Result<DesktopActionResponse> {
        let state = self.state(desktop_id);
        let epoch = state.epoch.get();
        state.in_flight.set(state.in_flight.get() + 1);
        DesktopAutomationState::clear(&state.idle_timer);
        let result = match self.act(desktop_id, &state, epoch, request, desktop, signal).await {
            Ok(response) => Ok(response),
            Err(caught) => {
                let error = if state.epoch.get() != epoch && !caught.is::<DesktopError>() { not_running().into() } else { desktop_error_of(caught) };
                if self.is_current(desktop_id, &state) {
                    let summary = failed_action_summary(request.action, request.keys.as_deref());
                    let draft = DesktopActionDraft::new(request.actor.clone(), request.action, summary, false);
                    self.record(desktop_id, DesktopActionDraft { error: Some(error.message().into()), ..draft });
                }
                Err(error)
            }
        };
        state.in_flight.set(state.in_flight.get() - 1);
        if self.is_current(desktop_id, &state) {
            // The agent holding control keeps it for another lapse period after each of its actions.
            let holds = state.control.borrow().as_ref().is_some_and(|control| {
                control.controller == DesktopController::Agent && same_actor(control.actor.as_ref(), Some(&request.actor))
            });
            if holds {
                self.arm_lapse(desktop_id, &state);
            }
            self.arm_idle_close(desktop_id, &state);
        }
        result
    }

    async fn act(
        self: &Rc<Self>,
        desktop_id: &str,
        state: &Rc<DesktopAutomationState>,
        epoch: i64,
        request: &DesktopActionRequest,
        desktop: &DesktopAutomationDesktop,
        signal: Option<&AbortSignal>,
    ) -> Result<DesktopActionResponse> {
        if !is_read_only_desktop_action(request.action) && state.controller() == Some(DesktopController::User) {
            return Err(controlled_by_user().into());
        }
        let open = self.automation_for(desktop_id, state, desktop).await?;
        let outcome = self.perform(ActionRun { desktop_id, state, epoch, open: &open, desktop, request, signal }).await?;
        // Closed meanwhile: its log is gone.
        if !self.is_current(desktop_id, state) {
            return Err(not_running().into());
        }
        let ActionOutcome { facts, screenshot, seq, cursor, wait, text } = outcome;
        let summary = action_summary(&facts);
        let entry = self.record(desktop_id, success_draft(request, summary, facts, screenshot.as_ref().map(|shot| shot.screenshot_id.clone())));
        let cursor = match cursor {
            Some(cursor) => Some(cursor),
            None => open.automation.pointer().await.ok(),
        };
        let control = state.control.borrow().clone();
        Ok(DesktopActionResponse {
            desktop_id: desktop_id.into(),
            action: request.action,
            summary: entry.summary.clone(),
            seq: open.seq_base + seq.unwrap_or_else(|| open.automation.seq()),
            display: open.automation.size(),
            cursor,
            changed: wait.map(|wait| wait.changed),
            timed_out: wait.map(|wait| wait.timed_out),
            waited_ms: wait.map(|wait| wait.waited_ms),
            text,
            screenshot,
            control,
            entry,
        })
    }

    /// The desktop stopped or its display went out of reach: close its automation (control and log stay). It is let go before this
    /// returns; the promise resolves once the close is done (callers that need not wait drop it).
    pub fn release(self: &Rc<Self>, desktop_id: &str) -> Promise<()> {
        let Some(state) = self.states.borrow().get(desktop_id).cloned() else { return Promise::resolved(()) };
        state.epoch.set(state.epoch.get() + 1);
        DesktopAutomationState::clear(&state.idle_timer);
        *state.opening.borrow_mut() = None;
        let Some(open) = state.automation.take() else { return Promise::resolved(()) };
        state.retire_seq(&open);
        let (logger, desktop_id) = (self.logger.clone(), desktop_id.to_owned());
        rt::spawn(async move {
            if let Err(error) = open.automation.close().await {
                logger.warn(&format!("Desktop {desktop_id}: closing its automation failed {error:?}"));
            }
        })
    }

    /// The desktop closed: its automation, control, log and screenshots go.
    pub async fn forget(self: &Rc<Self>, desktop_id: &str) {
        self.release(desktop_id).detach();
        let state = self.states.borrow_mut().shift_remove(desktop_id);
        if let Some(state) = state {
            DesktopAutomationState::clear(&state.lapse_timer);
        }
        self.log.forget(desktop_id);
        self.options.screenshots.remove(desktop_id).await;
    }

    /// Daemon shutdown: every automation closes, no timer stays. Resolves once the closes are done, so held buttons are released and
    /// borrowed keycodes restored on the X server before the daemon exits; at most [`SHUTDOWN_CLOSE_MS`] (each close gives up on a
    /// silent server by itself, but later than the daemon's own stop deadline).
    pub async fn shutdown(self: &Rc<Self>) {
        let states: Vec<_> = self.states.borrow().iter().map(|(desktop_id, state)| (desktop_id.clone(), state.clone())).collect();
        let mut closes = Vec::new();
        for (desktop_id, state) in states {
            closes.push(self.release(&desktop_id));
            DesktopAutomationState::clear(&state.lapse_timer);
        }
        let _ = rt::time::timeout(SHUTDOWN_CLOSE_MS, rt::promise::all_settled(closes)).await;
    }

    // Actions

    async fn perform(self: &Rc<Self>, run: ActionRun<'_>) -> Result<ActionOutcome> {
        let ActionRun { desktop, request, signal, .. } = run;
        let automation = &run.open.automation;
        let action = request.action;
        let facts = DesktopActionFacts::new(action);
        let button = request.button.unwrap_or(DesktopMouseButton::Left);
        let modifiers = request.modifiers.clone().unwrap_or_default();
        let outcome = match action {
            DesktopActionKind::Screenshot => {
                let size = automation.size();
                let region = match (&request.window_id, &request.region) {
                    (Some(window_id), _) => Some(window_region(&(desktop.windows)(), window_id, size)?),
                    (None, Some(region)) => Some(display_region(region, size)?),
                    (None, None) => None,
                };
                let shot = self.take_screenshot(&run, region).await?;
                return Ok(ActionOutcome::new(facts).with_shot(shot));
            }
            DesktopActionKind::Wait => {
                let kind = request.r#for.unwrap_or(DesktopWaitFor::Idle);
                let options = DesktopWaitOptions {
                    r#for: kind,
                    idle_ms: request.idle_ms.unwrap_or(DESKTOP_IDLE_DEFAULT_MS),
                    not_before: None,
                    // In the engine's numbers: before its first one when older, "now" when past the current one.
                    since: request.since.map(|since| since.saturating_sub(run.open.seq_base).min(automation.seq())),
                    region: request.region.as_ref().map(|region| display_region(region, automation.size())).transpose()?,
                    timeout_ms: request.timeout_ms.unwrap_or(DESKTOP_WAIT_DEFAULT_TIMEOUT_MS),
                    signal: signal.cloned(),
                };
                let result = automation.wait(options).await?;
                let wait = DesktopActionWaitFacts { r#for: kind, waited_ms: result.waited_ms, timed_out: result.timed_out };
                let facts = DesktopActionFacts { wait: Some(wait), ..facts };
                return Ok(ActionOutcome { seq: Some(result.seq), wait: Some(result), ..ActionOutcome::new(facts) });
            }
            DesktopActionKind::Move => {
                let point = self.point_at(&run, request.x, request.y).await?;
                automation.r#move(point.x, point.y, self.claim(&run)?.signal()).await?;
                DesktopActionFacts { point: Some(point), ..facts }
            }
            DesktopActionKind::Click => {
                let point = self.point_at(&run, request.x, request.y).await?;
                let count = request.count.unwrap_or(1);
                automation.click(point.x, point.y, x_button(button), count, &modifiers, self.claim(&run)?.signal()).await?;
                DesktopActionFacts { point: Some(point), button: Some(button), count: Some(count), modifiers: Some(modifiers), ..facts }
            }
            DesktopActionKind::MouseDown | DesktopActionKind::MouseUp => {
                let point = self.point_at(&run, request.x, request.y).await?;
                let input = self.claim(&run)?;
                if request.x.is_some() {
                    automation.r#move(point.x, point.y, input.signal()).await?;
                }
                automation.button(x_button(button), action == DesktopActionKind::MouseDown, input.signal()).await?;
                DesktopActionFacts { point: Some(point), button: Some(button), ..facts }
            }
            DesktopActionKind::Drag => {
                let from = self.point_at(&run, request.x, request.y).await?;
                let to = self.point_at(&run, request.to_x, request.to_y).await?;
                automation.drag(from, to, x_button(button), &modifiers, self.claim(&run)?.signal()).await?;
                DesktopActionFacts { point: Some(from), to: Some(to), button: Some(button), modifiers: Some(modifiers), ..facts }
            }
            DesktopActionKind::Scroll => {
                let point = self.point_at(&run, request.x, request.y).await?;
                let amount = request.amount.unwrap_or(DEFAULT_SCROLL_AMOUNT);
                // Always there: the request was checked for it.
                let direction = request.direction.ok_or_else(|| invalid("scroll needs direction."))?;
                automation.scroll(request.x.map(|_| point), direction, amount, &modifiers, self.claim(&run)?.signal()).await?;
                DesktopActionFacts { point: Some(point), direction: Some(direction), amount: Some(amount), modifiers: Some(modifiers), ..facts }
            }
            DesktopActionKind::Key => {
                let (keys, repeat) = (request.keys.clone().unwrap_or_default(), request.repeat.unwrap_or(1));
                automation.key(&keys, repeat, self.claim(&run)?.signal()).await?;
                DesktopActionFacts { keys: Some(keys), repeat: Some(repeat), ..facts }
            }
            DesktopActionKind::Type => {
                let text = request.text.clone().unwrap_or_default();
                automation.r#type(&text, self.claim(&run)?.signal()).await?;
                DesktopActionFacts { text: Some(text), ..facts }
            }
            DesktopActionKind::ClipboardGet => return Ok(ActionOutcome { text: Some(automation.get_clipboard().await?), ..ActionOutcome::new(facts) }),
            DesktopActionKind::ClipboardSet => {
                let text = request.text.clone().unwrap_or_default();
                automation.set_clipboard(&text, self.claim(&run)?.signal()).await?;
                return Ok(ActionOutcome::new(DesktopActionFacts { text: Some(text), ..facts }));
            }
        };
        let outcome = ActionOutcome::new(outcome);
        if request.screenshot != Some(true) {
            return Ok(outcome);
        }
        // Still for 300 ms counted from the end of the input (the engine's clock), not from the last change before it: an app that has
        // not redrawn yet must get the time to start.
        let settle = DesktopWaitOptions::new(DesktopWaitFor::Idle, SETTLE_IDLE_MS, SETTLE_TIMEOUT_MS);
        automation.wait(DesktopWaitOptions { not_before: Some(now_ms()), signal: signal.cloned(), ..settle }).await?;
        Ok(outcome.with_shot(self.take_screenshot(&run, None).await?))
    }

    /// Input runs only once control is the actor's (checked again: the user may have taken over meanwhile). The signal it returns
    /// aborts when the user takes over after this (or the caller goes away): the engine then stops the input before its turn or
    /// between its steps. Keep the claim until the input ended.
    fn claim(self: &Rc<Self>, run: &ActionRun<'_>) -> Result<InputClaim> {
        let held = run.state.control.borrow().clone();
        let next = agent_input_control(held.as_ref(), &run.request.actor, &self.now_iso()).ok_or_else(controlled_by_user)?;
        self.change_control(run.desktop_id, run.state, Some(next));
        let taken_over = run.state.input_abort.borrow().signal();
        Ok(InputClaim::any([taken_over].into_iter().chain(run.signal.cloned()).collect()))
    }

    /// The request's point in display pixels, or the pointer's when it names none.
    async fn point_at(&self, run: &ActionRun<'_>, x: Option<f64>, y: Option<f64>) -> Result<DesktopPoint> {
        match (x, y) {
            (Some(x), Some(y)) => self.display_point(run, x, y).await,
            _ => run.open.automation.pointer().await,
        }
    }

    /// A point in display pixels: (x, y) as given, or, with `screenshotId`, pixels of that screenshot mapped through its scale and
    /// origin (`DESKTOP_RESIZED` when the display size changed since). Outside the display (or the screenshot) is `INVALID_ARGUMENT`.
    async fn display_point(&self, run: &ActionRun<'_>, x: f64, y: f64) -> Result<DesktopPoint> {
        let DesktopSize { width, height } = run.open.automation.size();
        let (px, py) = (round_i64(x), round_i64(y));
        let Some(screenshot_id) = &run.request.screenshot_id else {
            if x >= width as f64 || y >= height as f64 {
                return Err(invalid(format!("{px}, {py} is outside the display ({width}×{height}).")).into());
            }
            return Ok(DesktopPoint { x: px.min(width - 1), y: py.min(height - 1) });
        };
        let meta = self.options.screenshots.meta(run.desktop_id, screenshot_id).await.ok_or_else(screenshot_not_found)?;
        if meta.display.width != width || meta.display.height != height {
            let was = format!("it was {}×{} when that screenshot was taken", meta.display.width, meta.display.height);
            let message = format!("The display is {width}×{height} now ({was}): take a new screenshot.");
            return Err(DesktopError::new(409, DESKTOP_RESIZED_CODE, message).into());
        }
        if x >= meta.width as f64 || y >= meta.height as f64 {
            return Err(invalid(format!("{px}, {py} is outside that screenshot ({}×{}).", meta.width, meta.height)).into());
        }
        // (A screenshot lies on the display it was taken of: the clamp only absorbs rounding.)
        let mapped = |origin: i64, value: f64, extent: i64| round_i64(origin as f64 + value * meta.scale).max(0).min(extent - 1);
        Ok(DesktopPoint { x: mapped(meta.origin.x, x, width), y: mapped(meta.origin.y, y, height) })
    }

    /// Capture, encode in the image workers, keep: the response's screenshot and what it observed.
    async fn take_screenshot(&self, run: &ActionRun<'_>, region: Option<DesktopRect>) -> Result<TakenScreenshot> {
        let capture = run.open.automation.capture(region).await?;
        let (origin, display, seq, cursor) = (capture.origin, capture.display, capture.seq, capture.cursor);
        let image = (self.options.encode)(capture, run.request.max_size.unwrap_or(DESKTOP_SCREENSHOT_DEFAULT_MAX)).await?;
        // Closed or stopped meanwhile: nothing is kept for it any more.
        if !self.is_current(run.desktop_id, run.state) || run.state.epoch.get() != run.epoch {
            return Err(not_running().into());
        }
        let EncodedDesktopScreenshot { mime_type, data, width, height, scale } = image;
        let kept = DesktopScreenshotImage { mime_type, data: data.clone() };
        let facts = DesktopScreenshotFacts { width, height, scale, origin, display };
        let screenshot_id = self.options.screenshots.save(run.desktop_id, kept, facts).await?;
        let info = DesktopScreenshotInfo { screenshot_id, mime_type, width, height, scale, origin };
        Ok(TakenScreenshot { screenshot: DesktopActionScreenshot { info, base64: rt::base64::encode(&data) }, seq, cursor })
    }

    // The automation, control and the log

    /// The desktop's automation: the open one, or a new one (one open at a time).
    async fn automation_for(self: &Rc<Self>, desktop_id: &str, state: &Rc<DesktopAutomationState>, desktop: &DesktopAutomationDesktop) -> Result<Rc<OpenAutomation>> {
        let current = state.automation.borrow().clone();
        if let Some(open) = current {
            if !open.automation.closed() {
                return Ok(open);
            }
            // Its connection dropped: a new one replaces it.
            *state.automation.borrow_mut() = None;
            state.retire_seq(&open);
            rt::spawn(async move { drop(open.automation.close().await) }).detach();
        }
        let opening = state.opening.borrow().clone();
        if let Some(opening) = opening {
            return opening.await;
        }
        let epoch = state.epoch.get();
        let target = (desktop.target)()?;
        let open = (self.options.open)(target);
        let (this, desktop_id, opened) = (self.clone(), desktop_id.to_owned(), state.clone());
        let opening = rt::spawn(async move {
            let automation = open.await?;
            if opened.epoch.get() != epoch || !this.is_current(&desktop_id, &opened) {
                let _ = automation.close().await;
                return Err(not_running().into());
            }
            let open = Rc::new(OpenAutomation { automation, seq_base: opened.next_seq_base.get() });
            *opened.automation.borrow_mut() = Some(open.clone());
            Ok(open)
        });
        *state.opening.borrow_mut() = Some(opening.clone());
        let (ended, state) = (opening.clone(), state.clone());
        rt::spawn(async move {
            let _ = ended.clone().await;
            state.opening.borrow_mut().take_if(|current| current.ptr_eq(&ended));
        })
        .detach();
        opening.await
    }

    fn change_control(self: &Rc<Self>, desktop_id: &str, state: &Rc<DesktopAutomationState>, control: Option<DesktopControl>) {
        if *state.control.borrow() == control {
            return;
        }
        *state.control.borrow_mut() = control;
        if state.controller() == Some(DesktopController::User) {
            // The agent's input in flight or queued stops (DESKTOP_CONTROLLED_BY_USER); later input claims anew.
            let stopped = state.input_abort.borrow().clone();
            stopped.abort_with(controlled_by_user().into());
            *state.input_abort.borrow_mut() = AbortController::new();
        }
        self.arm_lapse(desktop_id, state);
        if self.is_current(desktop_id, state) {
            (self.options.control_changed)(desktop_id);
        }
    }

    /// An agent's control lapses `DESKTOP_AGENT_CONTROL_LAPSE_MS` after its last action (one timer, re-armed by each).
    fn arm_lapse(self: &Rc<Self>, desktop_id: &str, state: &Rc<DesktopAutomationState>) {
        DesktopAutomationState::clear(&state.lapse_timer);
        if state.controller() != Some(DesktopController::Agent) {
            return;
        }
        let (this, id, lapsed) = (self.clone(), desktop_id.to_owned(), state.clone());
        let timer = set_timeout(DESKTOP_AGENT_CONTROL_LAPSE_MS, move || {
            *lapsed.lapse_timer.borrow_mut() = None;
            if lapsed.controller() == Some(DesktopController::Agent) {
                this.change_control(&id, &lapsed, None);
            }
        });
        *state.lapse_timer.borrow_mut() = Some(timer.unref());
    }

    /// No action running: the automation closes after `idle_close_ms` unless another comes. One that owns the clipboard is looked at
    /// again after another idle period instead (it closes once another client took the clipboard, or when the desktop stops).
    fn arm_idle_close(self: &Rc<Self>, desktop_id: &str, state: &Rc<DesktopAutomationState>) {
        DesktopAutomationState::clear(&state.idle_timer);
        if state.in_flight.get() > 0 || (state.automation.borrow().is_none() && state.opening.borrow().is_none()) {
            return;
        }
        let (this, id, idle) = (self.clone(), desktop_id.to_owned(), state.clone());
        let timer = set_timeout(self.idle_close_ms, move || {
            *idle.idle_timer.borrow_mut() = None;
            if idle.in_flight.get() > 0 {
                return;
            }
            let open = idle.automation.borrow().clone();
            if open.is_some_and(|open| open.automation.owns_clipboard()) {
                this.arm_idle_close(&id, &idle);
            } else {
                this.release(&id).detach();
            }
        });
        *state.idle_timer.borrow_mut() = Some(timer.unref());
    }

    /// Log a row and send it out (`desktop.action`).
    fn record(&self, desktop_id: &str, draft: DesktopActionDraft) -> DesktopActionEntry {
        let entry = self.log.append(desktop_id, draft);
        (self.options.action_logged)(DesktopActionEventPayload { desktop_id: desktop_id.into(), entry: entry.clone() });
        entry
    }

    /// Whether the desktop's state is still this one: not once it closed.
    fn is_current(&self, desktop_id: &str, state: &Rc<DesktopAutomationState>) -> bool {
        self.states.borrow().get(desktop_id).is_some_and(|current| Rc::ptr_eq(current, state))
    }

    fn state(&self, desktop_id: &str) -> Rc<DesktopAutomationState> {
        let fresh = || {
            Rc::new(DesktopAutomationState {
                automation: RefCell::default(),
                opening: RefCell::default(),
                epoch: Cell::new(0),
                in_flight: Cell::new(0),
                idle_timer: RefCell::default(),
                control: RefCell::default(),
                lapse_timer: RefCell::default(),
                input_abort: RefCell::new(AbortController::new()),
                next_seq_base: Cell::new(self.seq_origin),
            })
        };
        self.states.borrow_mut().entry(desktop_id.into()).or_insert_with(fresh).clone()
    }

    fn now_iso(&self) -> String {
        (self.now)().to_iso_string().unwrap_or_default()
    }
}

/// What the engine would refuse of a key combo or a text, checked before the action claims control: an unknown key name or an
/// untypeable character is a malformed request (400), not an action.
fn check_keys(request: &DesktopActionRequest) -> Result<()> {
    let checked = match request.action {
        DesktopActionKind::Key => parse_combo(request.keys.as_deref().unwrap_or("")).map(drop),
        DesktopActionKind::Type => keysyms_for_text(request.text.as_deref().unwrap_or("")).map(drop),
        _ => Ok(()),
    };
    checked.map_err(desktop_error_of)
}

/// A successful action's row: display coordinates, typed text cut to 60 characters, never clipboard contents.
fn success_draft(request: &DesktopActionRequest, summary: String, facts: DesktopActionFacts, screenshot_id: Option<String>) -> DesktopActionDraft {
    DesktopActionDraft {
        point: facts.point,
        to: facts.to,
        button: facts.button,
        count: facts.count,
        direction: facts.direction,
        text: facts.text.as_deref().filter(|_| facts.kind == DesktopActionKind::Type).map(logged_text),
        keys: facts.keys,
        screenshot_id,
        ..DesktopActionDraft::new(request.actor.clone(), request.action, summary, true)
    }
}

/// A crop to a window: its bounds, clipped to the display.
fn window_region(windows: &[DesktopWindow], window_id: &str, size: DesktopSize) -> Result<DesktopRect> {
    let window = windows.iter().find(|candidate| candidate.id.to_lowercase() == window_id.to_lowercase());
    let window = window.ok_or_else(|| DesktopError::new(404, "DESKTOP_WINDOW_NOT_FOUND", "No such window in this desktop."))?;
    let bounds = window.bounds.ok_or_else(|| invalid("window bounds unknown"))?;
    let (x, y) = (bounds.x.max(0), bounds.y.max(0));
    let right = size.width.min(bounds.x + bounds.width);
    let bottom = size.height.min(bounds.y + bounds.height);
    if right <= x || bottom <= y {
        return Err(invalid("That window is off the screen.").into());
    }
    Ok(DesktopRect { x, y, width: right - x, height: bottom - y })
}

/// A region given in display pixels, which must lie on the display.
fn display_region(region: &DesktopRect, size: DesktopSize) -> Result<DesktopRect> {
    if region.x + region.width > size.width || region.y + region.height > size.height {
        return Err(invalid(format!("region is outside the display ({}×{}).", size.width, size.height)).into());
    }
    Ok(*region)
}

fn invalid(message: impl Into<String>) -> DesktopError {
    DesktopError::new(400, DESKTOP_INVALID_ARGUMENT_CODE, message)
}

fn not_running() -> DesktopError {
    DesktopError::new(409, DESKTOP_NOT_RUNNING_CODE, "The desktop is not running.")
}

fn controlled_by_user() -> DesktopError {
    DesktopError::new(409, DESKTOP_CONTROLLED_BY_USER_CODE, "The user has control of this desktop: wait until they give it back, or ask them.")
}

fn screenshot_not_found() -> DesktopError {
    DesktopError::new(404, "DESKTOP_SCREENSHOT_NOT_FOUND", "No such screenshot of this desktop: take a new one.")
}

/// Any failure as the [`DesktopError`] the routes answer with.
fn desktop_error_of(error: rt::Error) -> rt::Error {
    if error.is::<DesktopError>() {
        return error;
    }
    if let Some(DesktopAutomationError { code, message }) = error.downcast_ref() {
        let status = if *code == DesktopAutomationErrorCode::InvalidArgument { 400 } else { 409 };
        return DesktopError::new(status, code.as_str(), message.as_str()).into();
    }
    if error.is::<ImagePoolBusyError>() {
        return DesktopError::new(503, "DESKTOP_BUSY", "Too many screenshots are being encoded right now; try again shortly.").into();
    }
    DesktopError::new(500, "DESKTOP_AUTOMATION_FAILED", error.message()).into()
}

#[cfg(test)]
#[path = "automation_service_test.rs"]
mod automation_service_test;
