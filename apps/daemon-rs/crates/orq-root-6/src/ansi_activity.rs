//! Port of apps/daemon/src/ansi-activity.ts
//!
//! TS default arguments `now = Date.now()` are `now: Option<i64>`: `None` is the clock.
use orq_api_5::api_pkg::{SessionActivity, SessionActivityState, SessionAttention};
use rt::time::Timer;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ScannerState {
    #[default]
    Ground,
    Esc,
    Csi,
    String,
    StringEsc,
}

/// Cap on a buffered OSC payload (UTF-16 units); anything longer is not a window title.
const MAX_OSC_PAYLOAD: usize = 1024;

/// Counts the bells of a byte stream and reads its window titles, across chunk boundaries.
#[derive(Debug, Default)]
pub struct BellScanner {
    state: ScannerState,
    /// Payload accumulated for the OSC string being scanned; `None` = not buffering.
    osc_payload: Option<String>,
    chunk_title: Option<String>,
}
impl BellScanner {
    pub fn new() -> Self {
        Self::default()
    }
    /// Last OSC 0 (icon+title) / OSC 2 (title) payload completed during the most recent [`Self::feed`], or `None` if that chunk finished no
    /// title. Reported by the feed the terminator lands in, so a title split across chunks still counts exactly once.
    pub fn chunk_title(&self) -> Option<&str> {
        self.chunk_title.as_deref()
    }
    /// Scan a chunk; the bells it rang (an OSC 9 / OSC 777 desktop notification counts as one).
    pub fn feed(&mut self, chunk: &str) -> i64 {
        todo!()
    }
}

/// Silence (ms) after the last output before working → idle.
pub const IDLE_MS: i64 = 3000;

/// Idle timeout once a session is title-driven. Longer than [`IDLE_MS`] because only title changes count as heartbeats there, and a spinner
/// retitles at its own (slower, coarser) cadence than it paints bytes.
const TITLE_DRIVEN_IDLE_MS: i64 = 4500;

/// Output arriving within this window of local input is treated as the echo of what was just typed, not as the session doing work. Only
/// ever blocks an idle → working WAKE-UP (see [`ActivityTracker::note_output`]).
pub const INPUT_ECHO_GRACE_MS: i64 = 1500;

/// Bells are suppressed for a much shorter window than heartbeats: a terminal's own beep (readline's tab-completion / end-of-history bell)
/// lands essentially with the keystroke's echo, while an agent ringing to ask a question does so later. For the agents with no hook
/// coverage and for shells the bell is the ONLY attention signal there is.
const BELL_ECHO_GRACE_MS: i64 = 250;

/// Max gap between title changes to stay on the same streak / stay title-driven.
pub const TITLE_STREAK_WINDOW_MS: i64 = 3000;

/// Title changes inside the window before titles become the sole heartbeat.
const TITLE_STREAK_THRESHOLD: i64 = 2;

rt::string_enum! {
    /// What made a session's activity change.
    pub enum ActivityCause { Output = "output", Idle = "idle", Bell = "bell", Hook = "hook", Input = "input", Exit = "exit" }
}
rt::string_enum! {
    /// What an agent's hook event says of its session.
    pub enum HookEventClass { Working = "working", Waiting = "waiting", Done = "done" }
}

/// `onChange`. It is given the tracker too, which TS's closures capture (to read [`ActivityTracker::has_hook_source`]).
pub type OnActivityChange = Rc<dyn Fn(&ActivityTracker, SessionActivity, ActivityCause)>;

/// Per-session activity state machine: the daemon-side single source of truth behind `SessionSummary.activity` and "session.activity"
/// events. Structural hook events (agent lifecycle) outrank byte-stream heuristics: output flow never overrides "waiting", and a bell never
/// downgrades a structural attention. `on_change` fires only on real transitions (state or attention changed), never on every output chunk.
///
/// Two heuristics keep the byte stream honest. Output within [`INPUT_ECHO_GRACE_MS`] of local input is the echo of what the user just typed
/// and cannot WAKE an idle session (nor, within the tighter bell window, ring it). And once a session has retitled itself twice inside
/// [`TITLE_STREAK_WINDOW_MS`] it is "title-driven": a live status spinner, whose constant repaints would otherwise read as endless work.
/// From then on only a title *change* is a heartbeat, which is also what tells the spinner from a one-off shell-prompt retitle.
pub struct ActivityTracker {
    /// For the idle timer.
    me: Weak<ActivityTracker>,
    on_change: Option<OnActivityChange>,
    scanner: RefCell<BellScanner>,
    last_output_at: Cell<Option<i64>>,
    state: Cell<SessionActivityState>,
    attention: Cell<Option<SessionAttention>>,
    attention_at: Cell<Option<i64>>,
    hook_source: Cell<bool>,
    idle_timer: RefCell<Option<Timer>>,
    last_input_at: Cell<Option<i64>>,
    last_title: RefCell<Option<String>>,
    last_title_change_at: Cell<Option<i64>>,
    title_streak: Cell<i64>,
}
impl ActivityTracker {
    /// An idle session with nothing to look at.
    pub fn new(on_change: Option<OnActivityChange>) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            on_change,
            scanner: RefCell::default(),
            last_output_at: Cell::new(None),
            state: Cell::new(SessionActivityState::Idle),
            attention: Cell::new(None),
            attention_at: Cell::new(None),
            hook_source: Cell::new(false),
            idle_timer: RefCell::new(None),
            last_input_at: Cell::new(None),
            last_title: RefCell::new(None),
            last_title_change_at: Cell::new(None),
            title_streak: Cell::new(0),
        })
    }
    /// Whether any managed hook event has arrived.
    pub fn has_hook_source(&self) -> bool {
        self.hook_source.get()
    }
    /// The PTY printed `chunk`.
    pub fn note_output(&self, chunk: &str, now: Option<i64>) {
        todo!()
    }
    /// A write reached the PTY: local input, which opens the echo windows [`Self::note_output`] applies.
    pub fn note_input(&self, now: Option<i64>) {
        todo!()
    }
    /// Latch hook coverage without a transition: called for every valid managed hook delivery, including events that classify to no
    /// structural state (e.g. a generic Claude Notification), so bells demote to state-only as soon as ANY hook event has arrived.
    pub fn note_hook_source(&self) {
        self.hook_source.set(true);
    }
    /// A structural event of the agent's hooks.
    pub fn apply_hook_event(&self, cls: HookEventClass, now: Option<i64>) {
        todo!()
    }
    /// The session's command exited: a finished process is something the user should look at, so it raises "finished" attention with a
    /// timestamp for the Attention Center. No push rides this: the "exit" cause is deliberately not a push-triggering one, since a
    /// hook-reporting agent already pushed "finished" and a bell-only one already pushed its bell.
    pub fn note_exit(&self, now: Option<i64>) {
        todo!()
    }
    /// The activity as the API sends it.
    pub fn snapshot(&self) -> SessionActivity {
        todo!()
    }
    /// Stops the idle timer.
    pub fn dispose(&self) {
        todo!()
    }
}
