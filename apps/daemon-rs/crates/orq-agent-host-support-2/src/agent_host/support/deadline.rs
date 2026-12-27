//! Port of apps/daemon/src/agent-host/support/deadline.ts
//!
//! Bounded waits (spec §3.1 "Every step that waits on a child has a deadline").
//!
//! The one place the design deliberately departs from T3, whose Codex handshake is an unbounded await: a provider that starts
//! but never answers would leave a thread `starting` for good. Every spawn-to-handshake window, resume/load call, cancel and
//! interrupt in this host goes through [`with_deadline`].
use rt::abort::AbortSignal;
use rt::{Deferred, Error, ErrorClass, Promise, Result};
use rt::time::{Timer, set_timeout};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

/// What [`with_deadline`] fails with when its window expires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeadlineExceededError {
    pub label: String,
    pub timeout_ms: i64,
}

impl DeadlineExceededError {
    /// `new DeadlineExceededError(label, timeoutMs)`.
    pub fn new(label: impl Into<String>, timeout_ms: i64) -> Self {
        Self { label: label.into(), timeout_ms }
    }
}

impl ErrorClass for DeadlineExceededError {
    fn name(&self) -> Cow<'static, str> {
        "DeadlineExceededError".into()
    }
    fn message(&self) -> String {
        format!("{} timed out after {}ms", self.label, self.timeout_ms)
    }
    fn props(&self) -> serde_json::Map<String, serde_json::Value> {
        [("label".to_owned(), self.label.clone().into()), ("timeoutMs".to_owned(), self.timeout_ms.into())].into_iter().collect()
    }
}

/// How long to wait, and what an expiry does. Built with [`DeadlineOptions::new`] and its setters, or literally.
#[derive(Default)]
pub struct DeadlineOptions {
    /// Named in the error message, so an expiry says which step gave up.
    pub label: String,
    pub timeout_ms: i64,
    /// Runs on expiry: where a caller kills the child rather than leaving the thread `starting` for good. Its own failure is
    /// swallowed: the deadline error is what the caller needs to see.
    pub on_timeout: Option<Box<dyn FnOnce() -> Result<()>>>,
    /// Aborts the wait early; the failure is this signal's reason.
    pub signal: Option<AbortSignal>,
}

impl DeadlineOptions {
    /// `{ label, timeoutMs }`.
    pub fn new(label: impl Into<String>, timeout_ms: i64) -> Self {
        Self { label: label.into(), timeout_ms, on_timeout: None, signal: None }
    }
    /// `onTimeout`, one that cannot fail. Set the field for one that can.
    pub fn on_timeout(mut self, f: impl FnOnce() + 'static) -> Self {
        self.on_timeout = Some(Box::new(move || {
            f();
            Ok(())
        }));
        self
    }
    /// `signal`; `None` leaves it out.
    pub fn signal(mut self, signal: impl Into<Option<AbortSignal>>) -> Self {
        self.signal = signal.into();
        self
    }
}

/// Race `work` against a timer. `work` (a promise, or any future) starts at once, before this returns, and is NOT cancelled by
/// an expiry or an abort: `on_timeout` is what makes the expiry effective. What `work` ends with after that is dropped. The
/// answer can be left alone (`.detach()`): the window still runs. Work that cannot fail is passed as `async { Ok(work.await) }`.
pub fn with_deadline<T: Clone + 'static>(work: impl Future<Output = Result<T>> + 'static, options: DeadlineOptions) -> Promise<Result<T>> {
    let DeadlineOptions { label, timeout_ms, on_timeout, signal } = options;
    let work = rt::spawn(work);

    if let Some(signal) = signal.as_ref().filter(|signal| signal.aborted()) {
        return Promise::resolved(Err(abort_reason(signal)));
    }

    let outcome: Deferred<Result<T>> = Deferred::new();
    let race = Rc::new(Race::default());

    let (expired, expiry) = (outcome.clone(), race.clone());
    // `on_timeout` is what kills a wedged child: this timer always runs. Callers that need an early exit pass `signal`.
    let timer = set_timeout(timeout_ms, move || {
        if expiry.finish() {
            // The deadline error is what the caller needs; a failing cleanup must not replace it.
            let _ = on_timeout.map(|run| run());
            expired.reject(DeadlineExceededError::new(label, timeout_ms).into());
        }
    });
    race.timer.replace(Some(timer));

    if let Some(signal) = signal {
        let (aborted, stop, reason) = (outcome.clone(), race.clone(), signal.clone());
        let id = signal.on_abort(move |_| {
            if stop.finish() {
                aborted.reject(abort_reason(&reason));
            }
        });
        race.abort.replace(Some((signal, id)));
    }

    let answer = outcome.promise();
    rt::spawn(async move {
        let result = work.await;
        if race.finish() {
            outcome.resolve(result);
        }
    })
    .detach();
    answer
}

/// What the first of work, expiry and abort to end the race clears away.
#[derive(Default)]
struct Race {
    settled: Cell<bool>,
    timer: RefCell<Option<Timer>>,
    abort: RefCell<Option<(AbortSignal, u64)>>,
}

impl Race {
    /// Whether the caller won: true once.
    fn finish(&self) -> bool {
        if self.settled.replace(true) {
            return false;
        }
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        if let Some((signal, id)) = self.abort.take() {
            signal.off(id);
        }
        true
    }
}

fn abort_reason(signal: &AbortSignal) -> Error {
    signal.reason().unwrap_or_else(|| Error::new("Aborted"))
}

/// The type of [`AGENT_HOST_DEADLINES`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentHostDeadlines {
    /// Spawn to protocol handshake (`initialize`, or the server's ready line).
    pub handshake_ms: i64,
    /// A health call after a server reports ready.
    pub health_ms: i64,
    /// `session/new`, `session/load`, `thread/resume`.
    pub session_open_ms: i64,
    /// One provider cancel, after which the child is retired.
    pub cancel_ms: i64,
    /// One child turn's interrupt during a fleet stop.
    pub interrupt_child_ms: i64,
    /// The whole fleet interrupt, however many children there are.
    pub interrupt_all_ms: i64,
    /// Pausing a continuing goal before a Stop reaches the provider (goals §5.5, §6.2.4). Short on purpose: a courtesy in front
    /// of the interrupt, which must never wait on it.
    pub goal_pause_ms: i64,
    /// The host's own `goalCommand {kind:"resume"}` of a goal it held for a deploy (goals §5.7). Longer than the pause: right
    /// after a session (re)start Codex first waits for its resume snapshot to settle (up to 2 s), then reads and sets the goal,
    /// all inside its own 10 s command window, which this outlasts so that the adapter's more precise refusal is what is logged.
    pub goal_resume_ms: i64,
    /// A prompt submit call (OpenCode's `promptAsync`).
    pub submit_ms: i64,
    /// A generic provider probe (version).
    pub probe_ms: i64,
    /// An auth probe, which may touch disk or the network.
    pub auth_probe_ms: i64,
    /// The ceiling for a provider snapshot that may have to start a server before it can read anything (E9): OpenCode's first
    /// snapshot is spawn to readiness ([`Self::handshake_ms`] + [`Self::health_ms`]), then the catalogue reads (each bounded, the
    /// longest [`Self::auth_probe_ms`]). A ceiling, not a target: each inner phase keeps its own tighter deadline.
    pub cold_snapshot_ms: i64,
}

/// The windows §3.1 and §4.5 state. Every adapter reads its deadlines from here, so a change is one edit.
pub const AGENT_HOST_DEADLINES: AgentHostDeadlines = AgentHostDeadlines {
    handshake_ms: 30_000,
    health_ms: 5_000,
    session_open_ms: 90_000,
    cancel_ms: 15_000,
    interrupt_child_ms: 3_000,
    interrupt_all_ms: 10_000,
    goal_pause_ms: 1_500,
    goal_resume_ms: 12_000,
    submit_ms: 10_000,
    probe_ms: 4_000,
    auth_probe_ms: 10_000,
    cold_snapshot_ms: 45_000,
};

/// The type of [`TURN_LIVENESS_WINDOWS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnLivenessWindows {
    pub idle_ms: i64,
    pub active_tool_ms: i64,
    /// The window while the thread's goal is `active` (goals §5.2): Grok runs a whole goal inside one prompt turn, and its
    /// verifier rounds go quiet for 10 to 20 minutes. It never SHORTENS the other two; the watchdog takes the longer window.
    pub goal_ms: i64,
}

/// Turn liveness watchdog windows (§3.1), stated here and nowhere else. The deadline does not start until the protocol has
/// produced observable progress, and is paused entirely while an approval or user-input request is pending: a turn waiting on a
/// human is not a stalled turn.
pub const TURN_LIVENESS_WINDOWS: TurnLivenessWindows = TurnLivenessWindows { idle_ms: 10 * 60_000, active_tool_ms: 30 * 60_000, goal_ms: 60 * 60_000 };

/// Goals §5.7: how long a `POST /goals/hold` keeps continuing goals held. The daemon renews it on every drain re-evaluation
/// (each settled turn, each 15 s health tick) while a deploy waits, so eight missed ticks mean it has stopped asking, and the
/// host resumes what it held.
pub const GOAL_HOLD_LEASE_MS: i64 = 120_000;

/// Goals §5.7: how long a held goal may sit idle, its own turn over and paused, while OTHER work still keeps the deploy's drain
/// waiting; then it is resumed, and may be held again when goals are once more all that is left. The daemon renews the lease
/// whatever blocks the drain, so without this bound such a goal would stay paused for hours. Three minutes: short other work
/// must not cause a pause/resume churn of rows, and long work must not leave the goal idle for its whole length.
pub const GOAL_HOLD_IDLE_MS: i64 = 3 * 60_000;

/// Goals §4.7, §5.5: how long a goal the provider continues by itself (Codex) still reads as CONTINUING with no turn running,
/// after its last turn settled or its session (re)started. Codex starts the next goal turn at once, so a continuation that has
/// not started within this is not work. The summary is recomputed on every read, so it flips without an event.
pub const GOAL_CONTINUATION_GRACE_MS: i64 = 60_000;

#[cfg(test)]
#[path = "deadline_test.rs"]
mod deadline_test;
