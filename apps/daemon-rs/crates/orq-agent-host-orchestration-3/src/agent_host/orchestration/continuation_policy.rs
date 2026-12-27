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
use orq_agent_host_1::agent_host::services::{LiveBackgroundTask, LiveBackgroundTaskKind};
use orq_agent_host_support_1::agent_host::host_protocol::{AUTO_CONTINUE_LOOP_MAX, AUTO_CONTINUE_LOOP_WINDOW_MS};
use orq_agent_host_support_2::agent_host::support::deadline::DeadlineExceededError;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ACTIVE_SUBAGENT_STATUSES, AdapterCapabilities, AutoContinue, CONTINUATION_STOPPED_WORK_MAX, ContinuationStoppedWork, ContinuationStoppedWorkKind,
    ContinueAfterRestart, PendingRequests, RuntimeSubagent, RuntimeSubagentAgentKind, RuntimeSubagentKind, ThreadSessionStatus, Turn, TurnState,
    UserInputResponseMode,
};
use rt::{Error, Regex, date, str16};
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
    if input.status == ThreadSessionStatus::Running
        && let Some(active_turn_id) = input.active_turn_id
    {
        if input.user_interrupted_turn_id == Some(active_turn_id) {
            return None;
        }
        let details = ContinuationDetails { request_cancelled: input.request_pending, ..stopped_work_fields(input.live, 0) };
        return Some(StopMark { turn_id: active_turn_id.to_owned(), details });
    }
    revival_mark_for(RevivalMarkInput { turns: input.turns, stopped: input.live, stop_at_ms: input.now_ms })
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
    if input.stopped.is_empty() {
        return None;
    }
    let latest = input.turns.last()?;
    let turn_id = latest.turn_id.as_ref()?;
    if matches!(latest.state, TurnState::Pending | TurnState::Running | TurnState::Interrupted) {
        return None;
    }
    if !input.stopped.iter().any(|item| item.kind == ContinuationStoppedWorkKind::Subagent) {
        let ended_at = latest.completed_at.as_deref().map_or(f64::NAN, date::parse);
        if !ended_at.is_finite() || input.stop_at_ms as f64 - ended_at >= REVIVAL_BACKGROUND_FRESH_MS as f64 {
            return None;
        }
    }
    Some(StopMark { turn_id: turn_id.clone(), details: ContinuationDetails { revival: true, ..stopped_work_fields(input.stopped, 0) } })
}

/// `stopped` as a marker records it: at most `CONTINUATION_STOPPED_WORK_MAX` named, the rest counted with `more_stopped` (0 when there are no
/// others). Only `stopped_work` and `more_stopped_work` are set: `ContinuationDetails { revival: true, ..stopped_work_fields(…) }`.
pub fn stopped_work_fields(stopped: &[ContinuationStoppedWork], more_stopped: i64) -> ContinuationDetails {
    let more = stopped.len() as i64 - CONTINUATION_STOPPED_WORK_MAX as i64 + more_stopped;
    ContinuationDetails {
        stopped_work: (!stopped.is_empty()).then(|| stopped.iter().take(CONTINUATION_STOPPED_WORK_MAX).cloned().collect()),
        more_stopped_work: (more > 0).then_some(more),
        ..Default::default()
    }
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
    let shells_survive = shells_survive(survival);
    let mut work = Vec::new();
    for task in live {
        if task.kind == LiveBackgroundTaskKind::Background && shells_survive {
            continue;
        }
        let row = roster.iter().find(|entry| entry.id == task.task_id);
        if row.is_some_and(|row| !is_own_work(row)) {
            continue;
        }
        let name = non_blank(row.map(|row| row.title.as_str()))
            .or_else(|| non_blank(task.title.as_deref()))
            .map(str::to_owned)
            .or_else(|| command_of(&task.task_id).filter(|command| non_blank(Some(command)).is_some()))
            .unwrap_or_else(|| task.task_id.clone());
        let kind = match task.kind {
            LiveBackgroundTaskKind::Agent => ContinuationStoppedWorkKind::Subagent,
            LiveBackgroundTaskKind::Background => ContinuationStoppedWorkKind::Background,
        };
        work.push(ContinuationStoppedWork { name, kind, origin: rt::Origin::new() });
    }
    work
}

/// R3: what a dead process left running, as its roster shows it: the work its crash stopped. Not work that outlives it ([`StopSurvival`]): the host
/// lifeline's group kill never reaches a Grok shell, which runs in a process session of its own.
pub fn active_top_level_work(roster: &[Rc<RuntimeSubagent>], survival: StopSurvival<'_>) -> Vec<ContinuationStoppedWork> {
    let shells_survive = shells_survive(survival);
    roster
        .iter()
        .filter(|row| {
            ACTIVE_SUBAGENT_STATUSES.contains(&row.status)
                && is_own_work(row)
                && !(shells_survive && row.agent_kind == RuntimeSubagentAgentKind::Background)
        })
        .map(|row| ContinuationStoppedWork {
            name: non_blank(Some(&row.title)).unwrap_or(&row.id).to_owned(),
            kind: match row.agent_kind {
                RuntimeSubagentAgentKind::Background => ContinuationStoppedWorkKind::Background,
                RuntimeSubagentAgentKind::Agent => ContinuationStoppedWorkKind::Subagent,
            },
            origin: rt::Origin::new(),
        })
        .collect()
}

/// `first`, then every item of `second` it does not name already.
pub fn merge_stopped_work(first: &[ContinuationStoppedWork], second: &[ContinuationStoppedWork]) -> Vec<ContinuationStoppedWork> {
    first.iter().chain(second.iter().filter(|item| !first.contains(item))).cloned().collect()
}

/// R5: an approval, or a question that parked its request, waits for the user.
pub fn request_pending(pending: &PendingRequests) -> bool {
    !pending.approvals.is_empty() || pending.user_inputs.iter().any(|question| question.response_mode != Some(UserInputResponseMode::Message))
}

/// R4: the automatic continues in a row that still count at `now_ms`: none once a message came in after the last one (a turn the host was asked for:
/// `Turn::user_message_id`; a turn the provider started by itself, such as a subagent's wake, is none), or once that turn is gone from the thread (a
/// rewind), and only those inside `AUTO_CONTINUE_LOOP_WINDOW_MS`.
pub fn auto_continue_chain(record: &[AutoContinue], turns: &[Turn], now_ms: i64) -> Vec<AutoContinue> {
    let Some(last) = record.last() else { return Vec::new() };
    let Some(at) = turns.iter().position(|turn| turn.turn_id.as_ref() == Some(&last.turn_id)) else { return Vec::new() };
    if turns.iter().skip(at + 1).any(|turn| turn.user_message_id.is_some()) {
        return Vec::new();
    }
    record
        .iter()
        .filter(|entry| {
            let at = date::parse(&entry.at);
            at.is_finite() && now_ms as f64 - at < AUTO_CONTINUE_LOOP_WINDOW_MS as f64
        })
        .cloned()
        .collect()
}

/// R4: the chain is as long as the cap allows: no continue is sent again.
pub fn loop_cap_reached(chain: &[AutoContinue]) -> bool {
    chain.len() as i64 >= AUTO_CONTINUE_LOOP_MAX
}

/// The chain with `entry` added, newest last, no longer than the cap counts.
pub fn with_auto_continue(chain: &[AutoContinue], entry: AutoContinue) -> Vec<AutoContinue> {
    let dropped = (chain.len() + 1).saturating_sub(AUTO_CONTINUE_LOOP_MAX as usize);
    chain.iter().cloned().chain([entry]).skip(dropped).collect()
}

/// R6: the wait (ms) before retrying a continuation whose start failed, or `None` when it is not retried: after [`CONTINUATION_RETRY_DELAYS_MS`]
/// retries, and for any failure that is not transient ([`is_transient_start_failure`]).
pub fn continuation_retry_delay(error: &Error, retries_done: usize) -> Option<i64> {
    let delay = CONTINUATION_RETRY_DELAYS_MS.get(retries_done)?;
    is_transient_start_failure(error).then_some(*delay)
}

/// A refusal: retrying it changes nothing (a usage limit, auth, a request the provider rejects).
fn permanent_failure() -> &'static Regex {
    rt::re!(
        r"usage limit|rate.?limit|quota|credit|unauthori[sz]ed|forbidden|authenticat|log ?in|sign ?in|api key|invalid|not found|no such|unsupported|minimum version|requires? version",
        "i"
    )
}

/// A start that ran out of time or lost its process mid-handshake.
fn transient_failure() -> &'static Regex {
    rt::re!(r"timed out|timeout|handshake|ECONNRESET|ECONNREFUSED|EPIPE|socket hang up|exited before|closed before|transport closed", "i")
}

/// R6: a provider start that timed out, or a resume handshake that failed: what a retry a little later can fix. Never a usage limit, an auth error or
/// a validation error: those are settled at once.
pub fn is_transient_start_failure(error: &Error) -> bool {
    if error.is::<DeadlineExceededError>() {
        return true;
    }
    let message = error.message();
    if permanent_failure().test(message) {
        return false;
    }
    error.name() == "CodexTransportClosedError" || transient_failure().test(message)
}

/// R7: a continuation may go without a prompt (Codex) only when nothing but the turn was cut: stopped work or a cancelled request needs the prompt
/// that says so, and a revival has no cut turn to continue at all. `details.stopped_work` is not read: `stopped` is the whole list.
pub fn promptless_allowed(details: &ContinuationDetails, stopped: &[ContinuationStoppedWork]) -> bool {
    !details.revival && !details.request_cancelled && stopped.is_empty() && details.more_stopped_work.unwrap_or(0) == 0
}

fn shells_survive(survival: StopSurvival<'_>) -> bool {
    survival.is_some_and(|capabilities| capabilities.background_shells_outlive_session == Some(true))
}

fn is_own_work(row: &RuntimeSubagent) -> bool {
    row.parent_agent_id.is_none() && !matches!(row.kind, RuntimeSubagentKind::Loop | RuntimeSubagentKind::Goal)
}

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !str16::trim(value).is_empty())
}
