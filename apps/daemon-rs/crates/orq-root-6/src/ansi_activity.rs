//! Port of apps/daemon/src/ansi-activity.ts
//!
//! TS default arguments `now = Date.now()` are `now: Option<i64>`: `None` is the clock.
use orq_api_5::api_pkg::{SessionActivity, SessionActivityState, SessionAttention};
use rt::date::iso;
use rt::time::{Timer, now_ms, set_timeout};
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

const BEL: char = '\u{07}';
const ESC: char = '\u{1b}';
const CSI: char = '\u{9b}';
const DCS: char = '\u{90}';
const SOS: char = '\u{98}';
const OSC: char = '\u{9d}';
const ST: char = '\u{9c}';
const PM: char = '\u{9e}';
const APC: char = '\u{9f}';

fn is_csi_final(ch: char) -> bool {
    ('\u{40}'..='\u{7e}').contains(&ch)
}

fn is_string_introducer(ch: char) -> bool {
    matches!(ch, DCS | SOS | OSC | PM | APC)
}

/// Counts the bells of a byte stream and reads its window titles, across chunk boundaries.
#[derive(Debug, Default)]
pub struct BellScanner {
    state: ScannerState,
    /// Payload accumulated for the OSC string being scanned; `None` = not buffering.
    osc_payload: Option<String>,
    /// UTF-16 units in `osc_payload`.
    osc_units: usize,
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
        let mut bells = 0;
        self.chunk_title = None;
        for ch in chunk.chars() {
            match self.state {
                ScannerState::Ground => match ch {
                    BEL => bells += 1,
                    ESC => self.state = ScannerState::Esc,
                    CSI => self.state = ScannerState::Csi,
                    _ if is_string_introducer(ch) => self.begin_string(ch == OSC),
                    _ => {}
                },
                ScannerState::Esc => match ch {
                    '[' | CSI => self.state = ScannerState::Csi,
                    ']' | 'P' | 'X' | '^' | '_' => self.begin_string(ch == ']'),
                    ESC => {}
                    _ if is_string_introducer(ch) => self.begin_string(ch == OSC),
                    _ => self.state = ScannerState::Ground,
                },
                ScannerState::Csi => {
                    if ch == ESC {
                        self.state = ScannerState::Esc;
                    } else if is_csi_final(ch) {
                        self.state = ScannerState::Ground;
                    }
                }
                ScannerState::String => match ch {
                    // A title payload never contains ESC, so anything but an ST terminator here means this string is not one.
                    ESC => self.state = ScannerState::StringEsc,
                    ST | BEL => bells += i64::from(self.end_string()),
                    _ => {
                        if let Some(payload) = &mut self.osc_payload {
                            self.osc_units += ch.len_utf16();
                            if self.osc_units > MAX_OSC_PAYLOAD {
                                self.osc_payload = None;
                            } else {
                                payload.push(ch);
                            }
                        }
                    }
                },
                ScannerState::StringEsc => {
                    if ch == '\\' {
                        bells += i64::from(self.end_string());
                    } else {
                        self.osc_payload = None;
                        self.state = if ch == ESC { ScannerState::StringEsc } else { ScannerState::String };
                    }
                }
            }
        }
        bells
    }
    fn begin_string(&mut self, is_osc: bool) {
        self.state = ScannerState::String;
        self.osc_payload = is_osc.then(String::new);
        self.osc_units = 0;
    }
    /// Terminator reached. An OSC 0/2 payload is this chunk's title; an OSC 9 (iTerm2/ConEmu) or OSC 777 (`notify`) payload is a desktop
    /// notification: the sequence IS the attention request, and returning true here is the only way it can be seen, since its terminating
    /// BEL was consumed as part of the string. Everything else (including an OSC 0/2 title's own BEL) is silent.
    fn end_string(&mut self) -> bool {
        self.state = ScannerState::Ground;
        let Some(payload) = self.osc_payload.take() else { return false };
        let Some(parts) = rt::re!(r"^([0-9]{1,4});([\s\S]*)$").exec(&payload) else { return false };
        match parts.str(1) {
            "0" | "2" => {
                self.chunk_title = Some(parts.str(2).to_owned());
                false
            }
            code => code == "9" || code == "777",
        }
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

/// Is `stamp` within `window` ms before `now`? A negative age (the wall clock jumped backwards) reads as "no", so a clock step can't leave
/// a session echo-suppressed or title-driven until the clock catches up.
fn within(stamp: Option<i64>, now: i64, window: i64) -> bool {
    stamp.is_some_and(|stamp| (0..window).contains(&(now - stamp)))
}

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
/// downgrades a structural attention. `on_change` fires on real transitions (state or attention changed) and on every bell that is not input
/// echo, never on every output chunk.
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
        let now = now.unwrap_or_else(now_ms);
        self.last_output_at.set(Some(now));
        let (rang, title) = {
            let mut scanner = self.scanner.borrow_mut();
            (scanner.feed(chunk) > 0, scanner.chunk_title.take())
        };
        let title_changed = self.note_title(title, now);
        // Echo grace only blocks a WAKE-UP. A session that is already working is streaming real output, and typing into it must not suppress
        // its heartbeats: a keystroke every <1500ms would otherwise starve the idle timer of every rearm and the session would go dark
        // mid-stream.
        let echo = self.state.get() != SessionActivityState::Working && within(self.last_input_at.get(), now, INPUT_ECHO_GRACE_MS);
        let heartbeat = !echo && (title_changed || !self.is_title_driven(now));
        let belled = rang && !within(self.last_input_at.get(), now, BELL_ECHO_GRACE_MS);

        let mut changed = false;
        if heartbeat && self.state.get() == SessionActivityState::Idle {
            self.state.set(SessionActivityState::Working);
            changed = true;
        }
        // "waiting" is structural: a TUI repaint at a permission prompt must not clear it, so output only rearms the idle timer for the
        // "working" state.
        if heartbeat && self.state.get() == SessionActivityState::Working {
            self.arm_idle_timer(now);
        }
        if belled && self.attention.get().is_none() {
            self.set_attention(Some(SessionAttention::Bell), now);
            changed = true;
        }
        if belled {
            self.emit(ActivityCause::Bell);
        } else if changed {
            self.emit(ActivityCause::Output);
        }
    }
    /// A write reached the PTY: local input, which opens the echo windows [`Self::note_output`] applies.
    pub fn note_input(&self, now: Option<i64>) {
        let now = now.unwrap_or_else(now_ms);
        self.last_input_at.set(Some(now));
        let mut changed = false;
        if self.attention.get().is_some() {
            self.set_attention(None, now);
            changed = true;
        }
        // Answering a prompt produces no hook event in any agent; the user's keystrokes are the answer. Optimistically resume "working": the
        // next hook event corrects if wrong.
        if self.state.get() == SessionActivityState::Waiting {
            self.state.set(SessionActivityState::Working);
            self.arm_idle_timer(now);
            changed = true;
        }
        if changed {
            self.emit(ActivityCause::Input);
        }
    }
    /// Latch hook coverage without a transition: called for every valid managed hook delivery, including events that classify to no
    /// structural state (e.g. a generic Claude Notification), so bells demote to state-only as soon as ANY hook event has arrived.
    pub fn note_hook_source(&self) {
        self.hook_source.set(true);
    }
    /// A structural event of the agent's hooks.
    pub fn apply_hook_event(&self, cls: HookEventClass, now: Option<i64>) {
        let now = now.unwrap_or_else(now_ms);
        self.hook_source.set(true);
        let before = self.key();
        match cls {
            HookEventClass::Working => {
                self.state.set(SessionActivityState::Working);
                self.set_attention(None, now);
                self.arm_idle_timer(now);
            }
            HookEventClass::Waiting => {
                self.state.set(SessionActivityState::Waiting);
                self.set_attention(Some(SessionAttention::NeedsInput), now);
                self.clear_idle_timer();
            }
            HookEventClass::Done => {
                self.state.set(SessionActivityState::Idle);
                self.set_attention(Some(SessionAttention::Finished), now);
                self.clear_idle_timer();
            }
        }
        if self.key() != before {
            self.emit(ActivityCause::Hook);
        }
    }
    /// The session's command exited: a finished process is something the user should look at, so it raises "finished" attention with a
    /// timestamp for the Attention Center. No push rides this: the "exit" cause is deliberately not a push-triggering one, since a
    /// hook-reporting agent already pushed "finished" and a bell-only one already pushed its bell.
    pub fn note_exit(&self, now: Option<i64>) {
        let now = now.unwrap_or_else(now_ms);
        self.clear_idle_timer();
        let before = self.key();
        self.state.set(SessionActivityState::Idle);
        self.set_attention(Some(SessionAttention::Finished), now);
        if self.key() != before {
            self.emit(ActivityCause::Exit);
        }
    }
    /// The activity as the API sends it.
    pub fn snapshot(&self) -> SessionActivity {
        SessionActivity {
            state: self.state.get(),
            attention: self.attention.get(),
            last_output_at: self.last_output_at.get().map(iso),
            needs_attention_at: Some(self.attention_at.get().map(iso)),
        }
    }
    /// Stops the idle timer.
    pub fn dispose(&self) {
        self.clear_idle_timer();
    }

    /// Record the title this chunk ended on and keep the streak. True only when the title actually CHANGED: a repaint that re-emits the
    /// same title is not a heartbeat.
    fn note_title(&self, title: Option<String>, now: i64) -> bool {
        if title.is_none() || title == *self.last_title.borrow() {
            return false;
        }
        let streaking = within(self.last_title_change_at.get(), now, TITLE_STREAK_WINDOW_MS);
        self.title_streak.set(if streaking { self.title_streak.get() + 1 } else { 1 });
        *self.last_title.borrow_mut() = title;
        self.last_title_change_at.set(Some(now));
        true
    }
    fn is_title_driven(&self, now: i64) -> bool {
        self.title_streak.get() >= TITLE_STREAK_THRESHOLD && within(self.last_title_change_at.get(), now, TITLE_STREAK_WINDOW_MS)
    }
    fn set_attention(&self, next: Option<SessionAttention>, now: i64) {
        if self.attention.get() == next {
            return;
        }
        self.attention.set(next);
        self.attention_at.set(next.map(|_| now));
    }
    fn arm_idle_timer(&self, now: i64) {
        self.clear_idle_timer();
        let me = self.me.clone();
        let timer = set_timeout(if self.is_title_driven(now) { TITLE_DRIVEN_IDLE_MS } else { IDLE_MS }, move || {
            let Some(this) = me.upgrade() else { return };
            *this.idle_timer.borrow_mut() = None;
            if this.state.get() == SessionActivityState::Working {
                this.state.set(SessionActivityState::Idle);
                this.emit(ActivityCause::Idle);
            }
        });
        *self.idle_timer.borrow_mut() = Some(timer.unref());
    }
    fn clear_idle_timer(&self) {
        if let Some(timer) = self.idle_timer.take() {
            timer.clear();
        }
    }
    fn key(&self) -> (SessionActivityState, Option<SessionAttention>) {
        (self.state.get(), self.attention.get())
    }
    fn emit(&self, cause: ActivityCause) {
        if let Some(on_change) = &self.on_change {
            on_change(self, self.snapshot(), cause);
        }
    }
}

#[cfg(test)]
#[path = "ansi_activity_test.rs"]
mod ansi_activity_test;
