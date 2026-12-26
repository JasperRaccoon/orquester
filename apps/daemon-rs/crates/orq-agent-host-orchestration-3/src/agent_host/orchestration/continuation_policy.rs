//! Port of apps/daemon/src/agent-host/orchestration/continuation-policy.ts
//!
//! Agent host: which threads a restart continues, and how (spec 2026-11-01 P1.2): the decisions the intentional stop
//! (`mark_threads_for_continuation`) and the boot reconcile (`reconcile_thread`) take, kept apart from those bodies.
//!
//! - **R2**: `/stop` marks a running turn, and a thread whose turn had ended but whose subagents or background commands the stop kills: a revival
//!   ([`stop_mark_for`], [`revival_mark_for`]). Background commands alone revive only a thread whose last turn ended less than
//!   [`REVIVAL_BACKGROUND_FRESH_MS`] before the stop: a days-old dev server is nothing the agent waits on.
//! - **R3**: a crash applies the same rule to the roster the dead process left ([`active_top_level_work`]).
//! - **R4**: a user's Stop before the teardown is never undone; a thread the hosts keep continuing ([`auto_continue_chain`]) is not continued again.
//! - **R6**: a transient start failure is retried, twice ([`continuation_retry_delay`]).
//! - **R7**: Codex's promptless continuation only when nothing but the turn was cut ([`promptless_allowed`]).
//!
//! Pure: no clock, no I/O. The orchestrator hands in what it read. A list TS may leave `undefined` is an empty slice here: it reads the same.
use orq_agent_host_1::agent_host::services::LiveBackgroundTask;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AutoContinue, ContinuationStoppedWork, ContinueAfterRestart, PendingRequests, RuntimeSubagent, ThreadSessionStatus, Turn,
};
use rt::Error;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

/// R2b: background commands alone revive a thread only this soon after its last turn ended.
pub const REVIVAL_BACKGROUND_FRESH_MS: i64 = 6 * 60 * 60_000;

/// R6: the waits before the first and the second retry of a continuation that failed to start.
pub const CONTINUATION_RETRY_DELAYS_MS: &[i64] = &[30_000, 120_000];

/// What a marker records of the stop besides its turn (R2, R5): the fields of [`ContinueAfterRestart`] of the same names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContinuationDetails {
    pub revival: bool,
    pub stopped_work: Option<Vec<ContinuationStoppedWork>>,
    pub more_stopped_work: Option<i64>,
    pub request_cancelled: bool,
}

/// A marker's turn and details, before the caller stamps it (`marked_at`). Derefs to its details; `ContinueAfterRestart { marked_at: …,
/// ..mark.into() }` is the stamped marker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StopMark {
    pub turn_id: String,
    pub details: ContinuationDetails,
}

impl Deref for StopMark {
    type Target = ContinuationDetails;
    fn deref(&self) -> &ContinuationDetails {
        &self.details
    }
}
impl DerefMut for StopMark {
    fn deref_mut(&mut self) -> &mut ContinuationDetails {
        &mut self.details
    }
}

impl From<StopMark> for ContinueAfterRestart {
    fn from(StopMark { turn_id, details }: StopMark) -> Self {
        let ContinuationDetails { revival, stopped_work, more_stopped_work, request_cancelled } = details;
        ContinueAfterRestart { turn_id, revival, stopped_work, more_stopped_work, request_cancelled, ..Default::default() }
    }
}

/// What [`stop_mark_for`] reads.
#[derive(Clone, Copy, Debug)]
pub struct StopMarkInput<'a> {
    /// The head's `session.status`.
    pub status: ThreadSessionStatus,
    /// The head's `session.active_turn_id`.
    pub active_turn_id: Option<&'a str>,
    pub turns: &'a [Turn],
    /// What the stop is about to kill: the thread's live subagents and background commands.
    pub live: &'a [ContinuationStoppedWork],
    /// An approval or a question the cut turn waits on (R5).
    pub request_pending: bool,
    /// The turn the user asked to stop, while that stop is under way.
    pub user_interrupted_turn_id: Option<&'a str>,
    pub now_ms: i64,
}

/// R2, at `/stop`, for a thread that opted in and has a cursor: the running turn, unless the user's Stop for it is already under way (R4); else a
/// revival ([`revival_mark_for`]); else nothing.
pub fn stop_mark_for(input: StopMarkInput<'_>) -> Option<StopMark> {
    todo!()
}

/// What [`revival_mark_for`] reads.
#[derive(Clone, Copy, Debug)]
pub struct RevivalMarkInput<'a> {
    pub turns: &'a [Turn],
    pub stopped: &'a [ContinuationStoppedWork],
    pub stop_at_ms: i64,
}

/// R2b / R3: a thread with no turn running whose stop killed `stopped`, when the stop is worth waking the agent for. Its latest turn must have
/// ended on its own: one still pending or running is not idle, and one the user interrupted is not revived (R4). Any subagent qualifies; background
/// commands alone only within [`REVIVAL_BACKGROUND_FRESH_MS`] of that turn's end.
pub fn revival_mark_for(input: RevivalMarkInput<'_>) -> Option<StopMark> {
    todo!()
}

/// `stopped` as a marker records it: at most `CONTINUATION_STOPPED_WORK_MAX` named, the rest counted with `more_stopped` (0 when there are no
/// others). Only `stopped_work` and `more_stopped_work` are set: `ContinuationDetails { revival: true, ..stopped_work_fields(…) }`.
pub fn stopped_work_fields(stopped: &[ContinuationStoppedWork], more_stopped: i64) -> ContinuationDetails {
    todo!()
}

/// What of a thread's work its adapter leaves running past a stop the user did not ask for: only `background_shells_outlive_session` is read.
/// `None`: no such adapter, so nothing survives.
pub type StopSurvival<'a> = Option<&'a AdapterCapabilities>;

/// The live work a stop of the thread's session kills, named as the agent knows it: the roster's title, the task's own, a shell's command
/// (`command_of(task_id)`), its id. Only the parent's own (a subagent's shells go with the subagent, which the parent relaunches), never a row that
/// drives work rather than does it (a scheduled prompt, a legacy goal), and never work that outlives the stop ([`StopSurvival`]: Grok's shells run
/// on, and naming them would have the agent start a second copy).
pub fn named_live_work(
    live: &[LiveBackgroundTask],
    roster: &[Rc<RuntimeSubagent>],
    command_of: impl Fn(&str) -> Option<String>,
    survival: StopSurvival<'_>,
) -> Vec<ContinuationStoppedWork> {
    todo!()
}

/// R3: what a dead process left running, as its roster shows it: the work its crash stopped. Not work that outlives it ([`StopSurvival`]): the host
/// lifeline's group kill never reaches a Grok shell, which runs in a process session of its own.
pub fn active_top_level_work(roster: &[Rc<RuntimeSubagent>], survival: StopSurvival<'_>) -> Vec<ContinuationStoppedWork> {
    todo!()
}

/// `first`, then every item of `second` it does not name already.
pub fn merge_stopped_work(first: &[ContinuationStoppedWork], second: &[ContinuationStoppedWork]) -> Vec<ContinuationStoppedWork> {
    todo!()
}

/// R5: an approval, or a question that parked its request, waits for the user.
pub fn request_pending(pending: &PendingRequests) -> bool {
    todo!()
}

/// R4: the automatic continues in a row that still count at `now_ms`: none once a message came in after the last one (a turn the host was asked for:
/// `Turn::user_message_id`; a turn the provider started by itself, such as a subagent's wake, is none), or once that turn is gone from the thread (a
/// rewind), and only those inside `AUTO_CONTINUE_LOOP_WINDOW_MS`.
pub fn auto_continue_chain(record: &[AutoContinue], turns: &[Turn], now_ms: i64) -> Vec<AutoContinue> {
    todo!()
}

/// R4: the chain is as long as the cap allows: no continue is sent again.
pub fn loop_cap_reached(chain: &[AutoContinue]) -> bool {
    todo!()
}

/// The chain with `entry` added, newest last, no longer than the cap counts.
pub fn with_auto_continue(chain: &[AutoContinue], entry: AutoContinue) -> Vec<AutoContinue> {
    todo!()
}

/// R6: the wait (ms) before retrying a continuation whose start failed, or `None` when it is not retried: after [`CONTINUATION_RETRY_DELAYS_MS`]
/// retries, and for any failure that is not transient ([`is_transient_start_failure`]).
pub fn continuation_retry_delay(error: &Error, retries_done: usize) -> Option<i64> {
    todo!()
}

/// R6: a provider start that timed out, or a resume handshake that failed: what a retry a little later can fix. Never a usage limit, an auth error or
/// a validation error: those are settled at once.
pub fn is_transient_start_failure(error: &Error) -> bool {
    todo!()
}

/// R7: a continuation may go without a prompt (Codex) only when nothing but the turn was cut: stopped work or a cancelled request needs the prompt
/// that says so, and a revival has no cut turn to continue at all. `details.stopped_work` is not read: `stopped` is the whole list.
pub fn promptless_allowed(details: &ContinuationDetails, stopped: &[ContinuationStoppedWork]) -> bool {
    todo!()
}
