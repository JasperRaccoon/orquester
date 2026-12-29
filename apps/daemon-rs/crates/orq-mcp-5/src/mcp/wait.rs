//! Port of apps/daemon/src/mcp/wait.ts
use indexmap::{IndexMap, IndexSet};
use orq_agent_chat_2::agent_chat::activity_ladder::{ChatActivityRung, resolve_chat_activity};
use orq_api_5::api_pkg::{EventMessage, SessionActivity, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    LatestTurnSummary, ReplyNoticeKind, ReplyWaitResponse, SETTLED_TURN_STATES, ThreadHeadQuery, ThreadHeadResponse, ThreadSessionStatus, TurnState,
    agent_chat_routes, reply_notice_text,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{ToolError, expect_ok};
use orq_mcp_1::mcp::result::fit_json_bytes;
use orq_mcp_4::mcp::reads::{list_sessions, read_session, read_thread_head};
use orq_mcp_4::mcp::views::reply_within;
use orq_mcp_catalog_1::mcp::catalog::contract::NowFn;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::promise::Deferred;
use rt::time::{Timer, monotonic_ms, set_timeout};
use rt::{Promise, Result, date, json, str16};
use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

/// What a watch holds: ONE session, whose close, or absence from the first read, fails the watch with SESSION_NOT_FOUND at once
/// rather than running it to the timeout, or every session `Select` admits.
#[derive(Clone)]
pub enum WatchScope {
    /// `{sessionId}`.
    Session(String),
    /// `{select}`.
    Select(Rc<dyn Fn(&SessionSummary) -> bool>),
}

impl WatchScope {
    /// `{select}`.
    pub fn select(select: impl Fn(&SessionSummary) -> bool + 'static) -> Self {
        Self::Select(Rc::new(select))
    }

    /// `{select: () => true}`.
    pub fn all() -> Self {
        Self::select(|_| true)
    }
}

impl fmt::Debug for WatchScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(id) => f.debug_tuple("Session").field(id).finish(),
            Self::Select(_) => f.write_str("Select(..)"),
        }
    }
}

type Evaluate<T> = Box<dyn Fn(&IndexMap<String, SessionSummary>) -> Option<T>>;

struct WatchOptions<T> {
    scope: WatchScope,
    evaluate: Evaluate<T>,
    timeout_ms: f64,
    signal: AbortSignal,
    now: NowFn,
    /// Default: [`DEFAULT_SETTLE_MS`].
    settle_ms: Option<i64>,
}

const DEFAULT_SETTLE_MS: i64 = 300;
const DEFAULT_REREAD_MS: f64 = 10_000.0;

/// An activity's attention stamp as an instant; none sorts first.
fn attention_stamp(activity: Option<&SessionActivity>) -> f64 {
    let at = activity.and_then(needs_attention_at).map_or(f64::NAN, date::parse);
    if at.is_nan() { f64::NEG_INFINITY } else { at }
}

/// `activity.needsAttentionAt` when it names an instant.
fn needs_attention_at(activity: &SessionActivity) -> Option<&str> {
    json::non_empty(activity.needs_attention_at.as_ref()?.as_deref())
}

/// An activity off the bus. TS only casts it, so a field that does not read (a state another build knows) never loses the attention
/// beside it.
fn read_activity(activity: &Value) -> SessionActivity {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    SessionActivity {
        state: activity.get("state").and_then(|state| json::from_ref(state).ok()).unwrap_or_default(),
        attention: activity.get("attention").and_then(|attention| json::from_ref(attention).ok()),
        last_output_at: activity.get("lastOutputAt").and_then(text),
        needs_attention_at: activity.get("needsAttentionAt").map(text),
    }
}

/// Ends the subscription with the wait, however it ends (`finally { off(); }`).
struct Off(Subscription);
impl Drop for Off {
    fn drop(&mut self) {
        self.0.off();
    }
}

/// Until `wake` settles, `ms` (cut to whole milliseconds, as Node's timers do) passes, or `signal` aborts from now on. Its timer and
/// its abort listener end with it.
async fn pause(ms: f64, signal: &AbortSignal, wake: Deferred<()>) {
    struct End<'a>(&'a AbortSignal, u64, Timer);
    impl Drop for End<'_> {
        fn drop(&mut self) {
            self.2.clear();
            self.0.off(self.1);
        }
    }
    let (timed, aborted) = (wake.clone(), wake.clone());
    let timer = set_timeout(ms as i64, move || {
        timed.resolve(());
    });
    let listener = signal.on_abort(move |_| {
        aborted.resolve(());
    });
    let _end = End(signal, listener, timer);
    wake.promise().await
}

/// `timeout_ms` less the elapsed time, which is the larger of the caller's clock and the monotonic one: the timers are real, and
/// a frozen `now` (the tools' test contexts) must never stop a timeout.
pub fn remaining_from(timeout_ms: f64, now: &NowFn) -> impl Fn() -> f64 + use<> {
    let now = now.clone();
    let started_at = now();
    let started_mono = monotonic_ms();
    move || timeout_ms - ((now() - started_at) as f64).max(monotonic_ms() - started_mono)
}

/// What a [`SessionEvents`] and its bus listener share.
#[derive(Default)]
struct Heard {
    count: Cell<u64>,
    closed: Cell<bool>,
    wake: RefCell<Option<Deferred<()>>>,
}

/// What the bus says about some sessions while a wait on them goes on, until it drops.
pub struct SessionEvents {
    heard: Rc<Heard>,
    _off: Off,
}

impl SessionEvents {
    /// Listens to the sessions `ids`.
    pub fn new(api: &dyn DaemonApi, ids: impl IntoIterator<Item: Into<String>>) -> Self {
        let watched: IndexSet<String> = ids.into_iter().map(Into::into).collect();
        let heard = Rc::new(Heard::default());
        let listener = heard.clone();
        let off = Off(api.subscribe(Rc::new(move |event| {
            if event.channel != "sessions" || !json::get_str(&event.payload, &["id"]).is_some_and(|id| watched.contains(id)) {
                return Ok(());
            }
            listener.count.set(listener.count.get() + 1);
            if event.r#type == "session.closed" {
                listener.closed.set(true);
            }
            let wake = listener.wake.take();
            if let Some(wake) = wake {
                wake.resolve(());
            }
            Ok(())
        })));
        Self { heard, _off: off }
    }

    /// Events so far: read before the reads a wait decides by, and given to [`Self::next`].
    pub fn count(&self) -> u64 {
        self.heard.count.get()
    }

    /// One of them was closed.
    pub fn closed(&self) -> bool {
        self.heard.closed.get()
    }

    /// Until the next event, `ms` or an abort; at once when one came after `seen` was read.
    pub async fn next(&self, seen: u64, ms: f64, signal: &AbortSignal) {
        if self.count() != seen {
            return;
        }
        let wake = Deferred::new();
        self.heard.wake.replace(Some(wake.clone()));
        pause(ms, signal, wake).await;
        self.heard.wake.replace(None);
    }
}

struct Watch<T> {
    /// The one session of a [`WatchScope::Session`].
    only: Option<String>,
    select: Rc<dyn Fn(&SessionSummary) -> bool>,
    evaluate: Evaluate<T>,
    /// Shared: copied only when an event changes the map an evaluation still reads.
    sessions: RefCell<Rc<IndexMap<String, SessionSummary>>>,
    closed: RefCell<IndexSet<String>>,
    /// Activity published while a list read is in flight, which that read may predate; `None` between reads.
    heard: RefCell<Option<IndexMap<String, Option<SessionActivity>>>>,
    wake: RefCell<Option<Deferred<()>>>,
    latched: RefCell<Option<Result<T>>>,
}

impl<T: Clone + 'static> Watch<T> {
    fn notify(&self) {
        let wake = self.wake.take();
        if let Some(wake) = wake {
            wake.resolve(());
        }
    }

    fn is_closed(&self, id: &str) -> bool {
        self.closed.borrow().contains(id)
    }

    fn close(&self, id: &str) {
        self.closed.borrow_mut().insert(id.to_owned());
    }

    fn set(&self, session: SessionSummary) {
        Rc::make_mut(&mut *self.sessions.borrow_mut()).insert(session.id.clone(), session);
    }

    /// Whether it was watched.
    fn delete(&self, id: &str) -> bool {
        Rc::make_mut(&mut *self.sessions.borrow_mut()).shift_remove(id).is_some()
    }

    /// A single-session watch ends on that session's close, whatever the caller's evaluate would make of it.
    fn evaluate(&self) -> Result<Option<T>> {
        if let Some(only) = self.only.as_deref().filter(|only| self.is_closed(only)) {
            return Err(ToolError::new("SESSION_NOT_FOUND", format!("Session \"{only}\" was closed while waiting.")).into());
        }
        let sessions = self.sessions.borrow().clone();
        Ok((self.evaluate)(&sessions))
    }

    /// The latched hit or failure, else what the state is now, latched when it ends the watch.
    fn check(&self) -> Option<Result<T>> {
        let latched = self.latched.borrow().clone();
        if latched.is_some() {
            return latched;
        }
        let found = self.evaluate().transpose();
        self.latched.replace(found.clone());
        found
    }

    /// An exited tab's summary carries no `activity` (the daemon drops it on exit), and its `finished` stamp arrives on the bus just
    /// after: a summary without one keeps ours.
    fn keep_activity(&self, mut s: SessionSummary) -> SessionSummary {
        if s.activity.is_none() {
            s.activity = self.sessions.borrow().get(&s.id).and_then(|known| known.activity.clone());
        }
        s
    }

    fn hear(&self, event: &EventMessage) -> Result<()> {
        if event.channel != "sessions" {
            return Ok(());
        }
        let id = json::non_empty(json::get_str(&event.payload, &["id"]));
        match event.r#type.as_str() {
            "session.created" | "session.updated" | "session.exited" => {
                let s = read_session(event.payload.clone())?;
                // A closed tab stays closed: the daemon can publish its exit after the close.
                if self.is_closed(&s.id) {
                    return Ok(());
                }
                if (self.select)(&s) {
                    let s = self.keep_activity(s);
                    self.set(s);
                } else if !self.delete(&s.id) {
                    return Ok(());
                }
            }
            "session.activity" => {
                let Some(id) = id else { return Ok(()) };
                let activity = event.payload.get("activity").filter(|activity| activity.is_object()).map(read_activity);
                if let Some(heard) = &mut *self.heard.borrow_mut() {
                    heard.insert(id.to_owned(), activity.clone());
                }
                let current = self.sessions.borrow().get(id).cloned();
                let Some(current) = current else { return Ok(()) };
                self.set(SessionSummary { activity, ..current });
            }
            "session.closed" => {
                let Some(id) = id else { return Ok(()) };
                self.close(id);
                if !self.delete(id) {
                    return Ok(());
                }
            }
            _ => return Ok(()),
        }
        self.check();
        self.notify();
        Ok(())
    }

    /// Built beside the old map, which `keep_activity` still reads; a closed id stays closed even when the list predates its close.
    /// Activity published during the read replaces the list's unless the list's attention stamp is later (a tie goes to the bus):
    /// the first read would otherwise lose it, as nothing is held before that read lands, and any re-read would overwrite it with an
    /// older reading. Returns the whole list.
    async fn reload(&self, api: &dyn DaemonApi) -> Result<Vec<SessionSummary>> {
        self.heard.replace(Some(IndexMap::new()));
        let list = list_sessions(api, None).await;
        let during = self.heard.take().unwrap_or_default();
        let list = list?;
        let mut next = IndexMap::new();
        for s in &list {
            if !(self.select)(s) || self.is_closed(&s.id) {
                continue;
            }
            let mut listed = self.keep_activity(s.clone());
            if let Some(Some(bus)) = during.get(&s.id)
                && attention_stamp(Some(bus)) >= attention_stamp(listed.activity.as_ref())
            {
                listed.activity = Some(bus.clone());
            }
            next.insert(listed.id.clone(), listed);
        }
        self.sessions.replace(Rc::new(next));
        Ok(list)
    }
}

/// Watch the daemon bus for the selected sessions and resolve the first hit of `evaluate`. Subscribes BEFORE the
/// initial read, so an event published during it is still evaluated, and evaluates after EVERY event about a watched session, latching
/// the first hit (or failure): a burst of events would otherwise be judged only by its last state, and a turn that settles and is at
/// once followed by the next would never be seen settled. Events about other sessions are ignored. Re-reads the list every
/// `DEFAULT_REREAD_MS` as a safety net, on its own schedule however busy the bus is; on a hit waits `settle_ms` and re-reads so siblings
/// stamped in the same host poll are seen together. `None` on timeout or abort. A closed session leaves the watch for good; scoped to
/// one session, its close ends the watch (SESSION_NOT_FOUND).
async fn watch_sessions<T: Clone + 'static>(api: &dyn DaemonApi, opts: WatchOptions<T>) -> Result<Option<T>> {
    let WatchOptions { scope, evaluate, timeout_ms, signal, now, settle_ms } = opts;
    let settle_ms = settle_ms.unwrap_or(DEFAULT_SETTLE_MS);
    let (only, select) = match scope {
        WatchScope::Session(id) => {
            let only = id.clone();
            (Some(id), Rc::new(move |s: &SessionSummary| s.id == only) as Rc<dyn Fn(&SessionSummary) -> bool>)
        }
        WatchScope::Select(select) => (None, select),
    };
    let watch = Rc::new(Watch {
        only,
        select,
        evaluate,
        sessions: RefCell::default(),
        closed: RefCell::default(),
        heard: RefCell::default(),
        wake: RefCell::default(),
        latched: RefCell::new(None),
    });
    let listener = watch.clone();
    let _off = Off(api.subscribe(Rc::new(move |event| listener.hear(event))));
    let remaining = remaining_from(timeout_ms, &now);
    // The safety net keeps its own schedule: an event waking the loop must not postpone it.
    let mut next_reread_at = monotonic_ms() + DEFAULT_REREAD_MS;
    let first = watch.reload(api).await?;
    // Missing from the first read, it closed before the watch could hear it: the same end as a close heard.
    if let Some(only) = watch.only.as_deref().filter(|only| !first.iter().any(|s| s.id == *only)) {
        watch.close(only);
    }
    loop {
        if signal.aborted() {
            return Ok(None);
        }
        if let Some(found) = watch.check() {
            let hit = found?;
            if settle_ms > 0 && (settle_ms as f64) < remaining() {
                pause(settle_ms as f64, &signal, Deferred::new()).await;
                if signal.aborted() {
                    return Ok(None);
                }
                watch.reload(api).await?;
                let settled = watch.evaluate()?;
                if settled.is_some() {
                    return Ok(settled);
                }
                watch.latched.replace(None);
                continue;
            }
            return Ok(Some(hit));
        }
        let left = remaining();
        if left <= 0.0 {
            return Ok(None);
        }
        let wake = Deferred::new();
        watch.wake.replace(Some(wake.clone()));
        pause(left.min(next_reread_at - monotonic_ms()).max(0.0), &signal, wake).await;
        if !signal.aborted() && monotonic_ms() >= next_reread_at {
            next_reread_at = monotonic_ms() + DEFAULT_REREAD_MS;
            watch.reload(api).await?;
        }
    }
}

/// What the wait started from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnBaseline {
    pub turn_id: Option<String>,
    pub completed_at: Option<String>,
    pub running: bool,
    /// The session read `error` already (a start that failed earlier): only a latest turn that moves counts then. Absent is no.
    pub errored: Option<bool>,
}

/// The baseline of a session as its summary reads now.
pub fn turn_baseline(s: &SessionSummary) -> TurnBaseline {
    let lt = latest_turn(s);
    TurnBaseline {
        turn_id: lt.and_then(|lt| lt.turn_id.clone()),
        completed_at: lt.and_then(|lt| lt.completed_at.clone()),
        running: turn_busy(s),
        errored: Some(s.chat_session_status == Some(ThreadSessionStatus::Error)),
    }
}

fn latest_turn(s: &SessionSummary) -> Option<&LatestTurnSummary> {
    s.latest_turn.as_ref()?.as_ref()
}

/// A turn starting or running, by the tab's summary.
fn turn_busy(s: &SessionSummary) -> bool {
    matches!(s.chat_session_status, Some(ThreadSessionStatus::Running | ThreadSessionStatus::Starting))
        || latest_turn(s).is_some_and(|lt| matches!(lt.state, TurnState::Running | TurnState::Pending))
}

rt::string_enum! {
    pub enum TurnOutcome {
        Completed = "completed",
        NeedsInput = "needs-input",
        PlanReady = "plan-ready",
        Interrupted = "interrupted",
        Failed = "failed",
        Timeout = "timeout",
    }
}

/// The outcome a turn wait ends on, or `None` while it goes on.
fn turn_outcome(s: &SessionSummary, baseline: &TurnBaseline) -> Option<TurnOutcome> {
    if s.has_pending_approvals == Some(true) || s.has_pending_user_input == Some(true) {
        return Some(TurnOutcome::NeedsInput);
    }
    let rung = resolve_chat_activity(s).rung;
    // A goal the provider continues by itself (Codex) starts its next turn within milliseconds of the last one settling, and
    // the host reports it continuing through the 60 s grace after that, and through a restart's owed resume, where the session may read
    // `error`. A host poll in that gap shows a new settled turn, or an error, while the work goes on: the ladder says working and holds
    // its error rung back, so the wait goes on as well, until the goal stops (paused, blocked, achieved…) or the timeout.
    if rung == ChatActivityRung::GoalContinuing {
        return None;
    }
    let lt = latest_turn(s);
    // Not the turn the wait started from: another one, or, for a steer into a running turn, that turn, now settled.
    let is_new = lt.is_some_and(|lt| lt.turn_id != baseline.turn_id || (baseline.running && lt.completed_at != baseline.completed_at));
    // plan-ready waits for a new turn too: the summary moves only on the host poll, so the first reads after implement_plan posts still
    // show the very plan being implemented.
    if is_new && rung == ChatActivityRung::PlanReady {
        return Some(TurnOutcome::PlanReady);
    }
    // An error the session already showed when the message was posted is the earlier failure (a CLI that never started): this message's
    // turn has not reached the summary yet. It counts once a settled latest turn moves: this message's own start failing settles a new
    // one (its pending row, which shows first, is not that yet).
    let moved = lt.is_some_and(|lt| {
        SETTLED_TURN_STATES.contains(&lt.state) && (lt.turn_id != baseline.turn_id || lt.completed_at != baseline.completed_at)
    });
    if s.chat_session_status == Some(ThreadSessionStatus::Error) && (baseline.errored != Some(true) || moved) {
        return Some(TurnOutcome::Failed);
    }
    let state = lt.filter(|_| is_new)?.state;
    if !SETTLED_TURN_STATES.contains(&state) {
        return None;
    }
    Some(match state {
        TurnState::Completed => TurnOutcome::Completed,
        TurnState::Failed => TurnOutcome::Failed,
        _ => TurnOutcome::Interrupted,
    })
}

/// [`wait_for_turn`]'s options.
#[derive(Clone)]
pub struct WaitForTurnOptions {
    /// May be fractional: a caller passes what its monotonic clock leaves.
    pub timeout_ms: f64,
    pub signal: AbortSignal,
    pub now: NowFn,
}

/// What a turn wait ended on.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnWaitResult {
    pub outcome: TurnOutcome,
    /// The summary that settled it; on a timeout, the last one seen.
    pub summary: Option<SessionSummary>,
}

/// The wait on one session's turn. Fails with SESSION_NOT_FOUND when the session closes, or is gone by the first read. An abort
/// ends it as `Timeout`.
pub async fn wait_for_turn(api: &dyn DaemonApi, session_id: &str, baseline: &TurnBaseline, opts: WaitForTurnOptions) -> Result<TurnWaitResult> {
    let last: Rc<RefCell<Option<SessionSummary>>> = Rc::default();
    let (seen, id, baseline) = (last.clone(), session_id.to_owned(), baseline.clone());
    let hit = watch_sessions(
        api,
        WatchOptions {
            scope: WatchScope::Session(session_id.to_owned()),
            evaluate: Box::new(move |sessions| {
                let s = sessions.get(&id)?;
                seen.replace(Some(s.clone()));
                let outcome = turn_outcome(s, &baseline)?;
                Some(TurnWaitResult { outcome, summary: Some(s.clone()) })
            }),
            timeout_ms: opts.timeout_ms,
            signal: opts.signal,
            now: opts.now,
            settle_ms: Some(0),
        },
    )
    .await?;
    Ok(hit.unwrap_or_else(|| TurnWaitResult { outcome: TurnOutcome::Timeout, summary: last.take() }))
}

/// Stamps compare as instants: the daemon writes UTC `toISOString()`, a caller's `after` may carry an offset or no milliseconds.
fn attention_qualifies(s: &SessionSummary, after: &str) -> bool {
    let activity = s.activity.as_ref().filter(|a| a.attention.is_some());
    activity.and_then(needs_attention_at).is_some_and(|at| date::parse(at) > date::parse(after))
}

/// [`wait_for_attention`]'s options.
#[derive(Clone)]
pub struct WaitForAttentionOptions {
    pub scope: WatchScope,
    /// An ISO instant, any offset: only attention after it counts.
    pub after: String,
    pub timeout_ms: f64,
    pub signal: AbortSignal,
    pub now: NowFn,
}

/// What an attention wait ended on.
#[derive(Clone, Debug, PartialEq)]
pub struct AttentionWaitResult {
    pub sessions: Vec<SessionSummary>,
    /// The latest attention instant, spelled as the daemon wrote it; `after` as given when nothing was found.
    pub cursor: String,
    pub timed_out: bool,
}

/// The wait. Scoped to one session, the session closing, or being gone by the first read, fails with SESSION_NOT_FOUND; a
/// `Select` scope (a project, or every session) just stops watching a closed session.
pub async fn wait_for_attention(api: &dyn DaemonApi, opts: WaitForAttentionOptions) -> Result<AttentionWaitResult> {
    let after = opts.after.clone();
    let hit = watch_sessions(
        api,
        WatchOptions {
            scope: opts.scope,
            evaluate: Box::new(move |sessions| {
                let q: Vec<_> = sessions.values().filter(|s| attention_qualifies(s, &after)).cloned().collect();
                (!q.is_empty()).then_some(q)
            }),
            timeout_ms: opts.timeout_ms,
            signal: opts.signal,
            now: opts.now,
            settle_ms: None,
        },
    )
    .await?;
    let Some(sessions) = hit else {
        return Ok(AttentionWaitResult { sessions: Vec::new(), cursor: opts.after, timed_out: true });
    };
    // The latest instant, spelled as the daemon wrote it.
    let cursor = sessions.iter().fold(opts.after.as_str(), |max, s| match s.activity.as_ref().and_then(needs_attention_at) {
        Some(at) if date::parse(at) > date::parse(max) => at,
        _ => max,
    });
    let cursor = cursor.to_owned();
    Ok(AttentionWaitResult { sessions, cursor, timed_out: false })
}

// Conversation waits: a chat's work state and final reply, waiting while chats work, and the
// reply-subscription wait with its release on cancel.

rt::string_enum! {
    /// A chat's state as the conversation tools report it.
    pub enum WorkState { Working = "working", NeedsInput = "needs-input", Idle = "idle", Failed = "failed" }
}

/// The latest finished turn of a [`WorkReport`]: its number, id and how it ended.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkReportTurn {
    pub turn: i64,
    pub turn_id: String,
    pub state: TurnState,
}

/// What a [`WorkReport`]'s chat waits on its user for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct WorkReportWaitingOn {
    pub approvals: i64,
    pub questions: i64,
}

/// What a chat looks like to the conversation tools: its state, its latest finished turn and that turn's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkReport {
    pub session_id: String,
    pub title: String,
    pub agent: String,
    pub state: WorkState,
    /// Turns started so far (read_transcript's numbers).
    pub turn_count: i64,
    pub last_turn: Option<WorkReportTurn>,
    /// That turn's final reply (another chat's words: content).
    pub reply: Option<String>,
    /// `true` or absent.
    pub reply_truncated: bool,
    /// The turn completed without a written reply; `hint` points at read_transcript. `true` or absent.
    pub empty_reply: bool,
    pub hint: Option<String>,
    /// Why the session or its latest turn failed.
    pub error: Option<String>,
    /// Not on the wire: the latest turn named an error, so TS set `error` before the reply and the key stays there.
    pub turn_error: bool,
    pub waiting_on: Option<WorkReportWaitingOn>,
}

/// The keys in the order TS's `workReport` sets them: a failed turn's `error` comes before the reply, a session's after it.
impl Serialize for WorkReport {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("sessionId", &self.session_id)?;
        map.serialize_entry("title", &self.title)?;
        map.serialize_entry("agent", &self.agent)?;
        map.serialize_entry("state", &self.state)?;
        map.serialize_entry("turnCount", &self.turn_count)?;
        if let Some(turn) = &self.last_turn {
            map.serialize_entry("lastTurn", turn)?;
        }
        if let Some(error) = self.error.as_ref().filter(|_| self.turn_error) {
            map.serialize_entry("error", error)?;
        }
        if let Some(reply) = &self.reply {
            map.serialize_entry("reply", reply)?;
        }
        if self.reply_truncated {
            map.serialize_entry("replyTruncated", &true)?;
        }
        if self.empty_reply {
            map.serialize_entry("emptyReply", &true)?;
        }
        if let Some(hint) = &self.hint {
            map.serialize_entry("hint", hint)?;
        }
        if let Some(error) = self.error.as_ref().filter(|_| !self.turn_error) {
            map.serialize_entry("error", error)?;
        }
        if let Some(waiting_on) = &self.waiting_on {
            map.serialize_entry("waitingOn", waiting_on)?;
        }
        map.end()
    }
}

/// The reply's ceiling in UTF-8 bytes of its JSON, inside the 60 000-byte result cap.
pub const WORK_REPLY_MAX_BYTES: i64 = 40_000;
const WORK_REPLY_MAX_CHARS: usize = 40_000;

/// Busy by the tab's summary alone: a turn starting or running, or a goal the provider continues.
fn summary_busy(s: &SessionSummary) -> bool {
    turn_busy(s)
        || s.goal.as_ref().and_then(Option::as_ref).is_some_and(|goal| goal.continuing)
        // A busy account switch: the chat is being stopped and moved, and takes no turn until it ends.
        || s.account_switch.as_ref().is_some_and(Option::is_some)
}

/// A chat's state from its summary AND its thread's head just read: the summary trails the host by up to one poll, so either one
/// saying busy is busy, and the thread's own open requests are the truth about needs-input.
pub fn work_state(s: &SessionSummary, thread: &ThreadHeadResponse) -> WorkState {
    if !thread.pending.approvals.is_empty() || !thread.pending.user_inputs.is_empty() {
        return WorkState::NeedsInput;
    }
    let head = &thread.head.session;
    if summary_busy(s)
        || head.active_turn_id.is_some()
        || matches!(head.status, ThreadSessionStatus::Running | ThreadSessionStatus::Starting)
        || thread.recent_turns.last().is_some_and(|last| !SETTLED_TURN_STATES.contains(&last.state))
    {
        return WorkState::Working;
    }
    if s.chat_session_status == Some(ThreadSessionStatus::Error) || head.status == ThreadSessionStatus::Error {
        return WorkState::Failed;
    }
    WorkState::Idle
}

/// The report of one chat, its summary and thread head (read with `reply_chars: WORK_REPLY_MAX_CHARS`) already read.
pub fn work_report(s: &SessionSummary, thread: &ThreadHeadResponse) -> WorkReport {
    let state = work_state(s, thread);
    let mut report = WorkReport {
        session_id: s.id.clone(),
        title: s.title.clone(),
        agent: s.ref_id.clone(),
        state,
        turn_count: thread.started_turn_count,
        last_turn: None,
        reply: None,
        reply_truncated: false,
        empty_reply: false,
        hint: None,
        error: None,
        turn_error: false,
        waiting_on: None,
    };
    if let Some(settled) = &thread.last_settled_turn {
        let turn = &settled.turn;
        report.last_turn = Some(WorkReportTurn {
            turn: settled.ordinal.unwrap_or(thread.started_turn_count),
            // The latest settled turn WITH an id.
            turn_id: turn.turn_id.clone().unwrap_or_default(),
            state: turn.state,
        });
        if let Some(message) = json::non_empty(turn.error_message.as_deref()).filter(|_| turn.state == TurnState::Failed) {
            report.error = Some(message.to_owned());
            report.turn_error = true;
        }
    }
    let reply = reply_within(thread.last_reply.as_ref().and_then(Option::as_ref), WORK_REPLY_MAX_CHARS);
    if let Some(reply) = reply.filter(|reply| !str16::trim(&reply.text).is_empty()) {
        let fitted = fit_json_bytes(&reply.text, WORK_REPLY_MAX_BYTES);
        report.reply = Some(fitted.text.to_owned());
        report.reply_truncated = reply.truncated || fitted.truncated;
    } else if report.last_turn.as_ref().is_some_and(|turn| turn.state == TurnState::Completed) {
        report.empty_reply = true;
        report.hint = Some(reply_notice_text(ReplyNoticeKind::Empty, &s.title, &s.id, None));
    }
    if state == WorkState::Failed
        && let Some(message) = json::non_empty(thread.head.session.last_error.as_deref())
    {
        report.error = Some(message.to_owned());
    }
    if state == WorkState::NeedsInput {
        report.waiting_on =
            Some(WorkReportWaitingOn { approvals: thread.pending.approvals.len() as i64, questions: thread.pending.user_inputs.len() as i64 });
    }
    report
}

/// A chat's report now; `None` once it is closed. Reads the thread's head, never its whole snapshot. Without `sessions` it lists
/// them itself.
pub async fn read_work_report(api: &dyn DaemonApi, session_id: &str, sessions: Option<&[SessionSummary]>) -> Result<Option<WorkReport>> {
    let listed;
    let sessions = match sessions {
        Some(sessions) => sessions,
        None => {
            listed = list_sessions(api, None).await?;
            &listed
        }
    };
    let Some(summary) = sessions.iter().find(|s| s.id == session_id) else { return Ok(None) };
    match read_thread_head(api, session_id, &ThreadHeadQuery { reply_chars: Some(WORK_REPLY_MAX_CHARS), ..Default::default() }).await {
        Ok(thread) => Ok(Some(work_report(summary, &thread))),
        // Closed between the list and the read.
        Err(error) if error.downcast_ref::<ToolError>().is_some_and(|e| e.code == "THREAD_NOT_FOUND" || e.code == "NOT_FOUND") => Ok(None),
        Err(error) => Err(error),
    }
}

/// How long a wait whose reads said "still working" waits for the bus before looking again anyway (a safety net).
const WORK_RECHECK_MS: f64 = 10_000.0;

/// [`wait_while_working`]'s options.
#[derive(Clone)]
pub struct WaitWhileWorkingOptions {
    /// May be fractional, as [`WaitForTurnOptions::timeout_ms`].
    pub timeout_ms: f64,
    pub signal: AbortSignal,
    pub now: NowFn,
    /// The states that end the wait. Default: anything but working.
    pub until: Option<Rc<dyn Fn(WorkState) -> bool>>,
    /// Look only after the next bus event about one of them (or the safety re-check): for a caller the host just refused for a
    /// reason these reads may not see yet, so it never re-asks in a loop.
    pub after_next_event: bool,
}

impl WaitWhileWorkingOptions {
    /// With the default `until`, looking at once.
    pub fn new(timeout_ms: f64, signal: AbortSignal, now: NowFn) -> Self {
        Self { timeout_ms, signal, now, until: None, after_next_event: false }
    }
}

/// What [`wait_while_working`] ended on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaitWhileWorkingResult {
    /// By session id; `None` for a closed chat.
    pub reports: IndexMap<String, Option<WorkReport>>,
    pub timed_out: bool,
    pub cancelled: bool,
}

/// Wait while every chat of `ids` is working: until one of them reaches a state `until` accepts, closes, the timeout passes or
/// `signal` aborts. Event-driven on the daemon bus (each event about one of them re-reads them), never a polling sleep; the reads
/// are the thread's own, so a summary one poll behind never ends the wait early.
pub async fn wait_while_working(api: &dyn DaemonApi, ids: &[String], opts: WaitWhileWorkingOptions) -> Result<WaitWhileWorkingResult> {
    let WaitWhileWorkingOptions { timeout_ms, signal, now, until, after_next_event } = opts;
    let until = until.unwrap_or_else(|| Rc::new(|state| state != WorkState::Working));
    let remaining = remaining_from(timeout_ms, &now);
    let events = SessionEvents::new(api, ids);
    if after_next_event && !signal.aborted() && remaining() > 0.0 {
        events.next(events.count(), remaining().min(WORK_RECHECK_MS), &signal).await;
    }
    loop {
        let seen = events.count();
        let sessions = list_sessions(api, None).await?;
        // A summary that says busy (no open request) is working whatever the thread says: no thread read.
        let plainly_working = |id: &str| {
            sessions.iter().find(|s| s.id == id).is_some_and(|summary| {
                summary.has_pending_approvals != Some(true)
                    && summary.has_pending_user_input != Some(true)
                    && summary_busy(summary)
                    && !until(WorkState::Working)
            })
        };
        let mut reports = IndexMap::new();
        let mut ended = false;
        for id in ids {
            if plainly_working(id) {
                continue;
            }
            let report = read_work_report(api, id, Some(&sessions)).await?;
            if report.as_ref().is_none_or(|report| until(report.state)) {
                ended = true;
            }
            reports.insert(id.clone(), report);
        }
        let left = remaining();
        if ended || signal.aborted() || left <= 0.0 {
            // The answer reports every session in full.
            for id in ids {
                if !reports.contains_key(id) {
                    let report = read_work_report(api, id, Some(&sessions)).await?;
                    reports.insert(id.clone(), report);
                }
            }
            return Ok(WaitWhileWorkingResult { reports, timed_out: !ended && !signal.aborted(), cancelled: !ended && signal.aborted() });
        }
        events.next(seen, left.min(WORK_RECHECK_MS), &signal).await;
    }
}

/// Attach the caller's waiter to one reply subscription (socket-only route) until the bound turn's reply, `timeout_seconds`, or
/// that turn asking its user something. `DaemonApi::request` cannot abort its in-process inject, so when `signal`
/// aborts (the provider cancelled the call, the turn was stopped) the waiter is RELEASED through its own route. The router keeps a
/// release tombstone: a release that lands before the waiter attached still turns the subscription into `notify` (the late wait
/// answers at once), and a reply a waiter already took is re-delivered as a message, as is one whose tool result never reached the
/// provider (`delivered` resolving false, as `request_secret` and the approval cards read it). The release outlives this call,
/// hence the `Rc`.
pub async fn await_reply_subscription(
    api: &Rc<dyn DaemonApi>,
    target_id: &str,
    subscription_id: &str,
    timeout_seconds: i64,
    signal: &AbortSignal,
    delivered: Option<Promise<bool>>,
) -> Result<ReplyWaitResponse> {
    // One release per call at most: a cancel and an undelivered result are the same call going away.
    let released = Cell::new(false);
    let (releasing, release_path) = (api.clone(), agent_chat_routes::reply_subscription_release(target_id, subscription_id));
    let release = Rc::new(move || {
        if released.replace(true) {
            return;
        }
        let (api, path) = (releasing.clone(), release_path.clone());
        rt::spawn(async move {
            let _ = api.request(DaemonMethod::Post, &path, DaemonRequestOptions::default()).await;
        })
        .detach();
    });
    let (waiter, wait_path) = (api.clone(), agent_chat_routes::reply_subscription_wait(target_id, subscription_id));
    let body = Some(json!({ "timeoutSeconds": timeout_seconds }));
    let waiting = rt::spawn(async move { waiter.request(DaemonMethod::Post, &wait_path, DaemonRequestOptions { body, ..Default::default() }).await });
    let mut listener = None;
    if signal.aborted() {
        release();
    } else {
        let release = release.clone();
        listener = Some(signal.on_abort(move |_| release()));
    }
    let answer = waiting.await;
    if let Some(listener) = listener {
        signal.off(listener);
    }
    let answer: ReplyWaitResponse = expect_ok(answer?)?;
    // The waiter took the reply: if the call's result never reaches the provider, the router sends it as a message.
    if let Some(delivered) = delivered.filter(|_| matches!(answer, ReplyWaitResponse::Replied { .. })) {
        rt::spawn(async move {
            if !delivered.await {
                release();
            }
        })
        .detach();
    }
    Ok(answer)
}

#[cfg(test)]
#[path = "wait_test.rs"]
mod wait_test;
