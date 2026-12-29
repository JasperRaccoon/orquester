//! Port of apps/daemon/src/workflows/agent/watch.ts
//!
//! Watching an unattended agent.
//!
//! Event-driven: the watcher subscribes to the daemon bus (`api.subscribe`) and re-reads the session summary and thread on every event
//! about its session, plus a safety re-read every 10 s: a parked Claude turn writes its usage-limit warning without moving the summary.
//! No sleeps: every wait is the injected clock's timer or a bus event.
//!
//! While a busy account switch is in flight on the chat (`summary.account_switch`) it decides nothing: the daemon stops the turn itself,
//! refuses answers meanwhile, and continues the work on the other account. A goal it paused has a minute to go on before the stopped turn
//! counts; that wait is handed out ([`WatchOutcome::GoalResume`]) for the caller to persist and pass back, so a new watch after a restart
//! keeps it.
//!
//! What it decides, in order, on every other observation (only rows / turns after the block's baseline):
//!   0. the chat runs on another account than the caller knows → [`WatchOutcome::Account`], before anything is put on it;
//!   1. an account failure (usage limit / auth, `failure_reason_of_activity`) → the failover loop;
//!   2. an open question → answer it (never /dismiss), message-mode ones too;
//!   3. an open approval (should not happen under full access) → accept;
//!   4. a plan card on a settled turn (the model called ExitPlanMode anyway) → implement it;
//!   5. a failed / interrupted new turn, or a session that went `error` → `agent_error`;
//!   6. done = the latest turn settled after the baseline AND the ladder's rung is `completed` (no background work, no continuing goal,
//!      nothing pending), or `monitoring` (only watch loops, e.g. a dev server) after a 60 s grace when `whenOnlyWatchLoopsRemain:
//!      "finish"`, held for a 5 s quiet window, because a background agent finishing can wake the parent into a provider-started turn.
//!      After background work ENDED with no turn settling since (`background_ended_at`), the window is 90 s (`wake_quiet_ms`): the woken
//!      reply may take longer than 5 s to become a turn. The Claude CLI streams its first block (a long thinking block: many seconds)
//!      before the frame that opens the turn, and a host from before the adapter's wake signal (`session.state.changed {running}` at the
//!      held `message_start`) showed the thread idle and finished all that time, so the block ended with the launch message as its
//!      output. The adapter's signal is the fix at the source; this is the guard for a host without it and for any provider whose wake
//!      lags. Done without the long window once a turn settled after the background work ended: that turn IS the wake;
//!
//! and `maxMinutes` / the run's cancel end the watch from outside.
//!
//! The watcher itself performs NO side effect: it returns what to do, and the executor persists its `WaitingOn` before doing it.
use super::classify::{
    AgentBaseline, activity_line, agent_error_message, failure_after_baseline, is_new_turn, is_settled, items_after_baseline,
};
use indexmap::IndexSet;
use orq_api_5::api_pkg::{SYSTEM_ACCOUNT_ID, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ActivityFailureReason, AgentGoalStatus, ApprovalDecision, ChatBusySwitchGoal, ChatBusySwitchState, IDENTITY_CHANGED_ACTIVITY_KIND,
    PendingApproval, PendingUserInput, ThreadItem, ThreadMessageRole, ThreadSessionStatus, ThreadSnapshotPayload, TurnState,
    agent_chat_routes, failure_reason_of_activity, is_plan_implementation_message,
};
use orq_chat_client_1::chat_client::{ChatActivityRung, DaemonApi, expect_ok, list_sessions, read_thread, resolve_chat_activity};
use orq_config_3::config_pkg::AgentWatchLoopsPolicy;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonRequestOptions};
use orq_workflows_1::workflows::contracts::{Clock, WorkflowLogger};
use orq_workflows_agent_1::workflows::agent::prompt::AUTONOMOUS_ANSWER;
use rt::abort::AbortSignal;
use rt::date::{self, Date};
use rt::events::Subscription;
use rt::{Deferred, Error, Result, json, num, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// How long "done" must hold before the output is read.
const QUIET_MS: f64 = 5_000.0;
/// How long "done" must hold when background work ended after the latest settled turn (a wake may still come).
const WAKE_QUIET_MS: f64 = 90_000.0;
/// How long only watch loops must remain before [`AgentWatchLoopsPolicy::Finish`] finishes.
const MONITOR_GRACE_MS: f64 = 60_000.0;
/// How long a goal a busy account switch paused may take to go on: `/goal resume` opens no turn, and starts the session first.
const GOAL_RESUME_MS: f64 = 60_000.0;
/// The safety re-read, whatever the bus says.
const REREAD_MS: f64 = 10_000.0;
/// At most one `activity` update per this long.
const ACTIVITY_THROTTLE_MS: f64 = 2_000.0;

/// The goal a busy account switch paused and sets going again after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalResumeWait {
    /// ISO time: past it the stopped turn counts.
    pub until: String,
    /// The thread's last turn meanwhile.
    pub turn_id: Option<String>,
}

/// What [`watch_agent`] ends on: what the executor does next.
#[derive(Clone, Debug, PartialEq)]
pub enum WatchOutcome {
    Done,
    /// The chat's account is not `input.account_id`: a user switched it. Watch on with this one.
    Account { account_id: String },
    /// `input.goal_resume` changed: persist it and watch on with this one (`None`: over).
    GoalResume { wait: Option<GoalResumeWait> },
    Failure { failure: ActivityFailureReason },
    Question { request: PendingUserInput },
    Approval { request: PendingApproval },
    /// A proposed plan to implement, whole.
    Plan { markdown: String },
    Failed { message: String },
    /// The session is no longer listed.
    Closed,
    Timeout,
    Cancelled,
}

/// What [`watch_agent`] watches and until when.
#[derive(Clone)]
pub struct WatchInput {
    pub api: Rc<dyn DaemonApi>,
    pub session_id: String,
    pub baseline: AgentBaseline,
    pub clock: Rc<dyn Clock>,
    pub signal: AbortSignal,
    /// Wall clock: `maxMinutes` from the block's start (waits for a reset excluded).
    pub deadline_at: Date,
    pub when_only_watch_loops_remain: AgentWatchLoopsPolicy,
    /// Request ids this block already answered (a snapshot may list one for a moment longer).
    pub handled: IndexSet<String>,
    /// The account the caller believes the chat runs on ("system" for the CLI's own login). `None`: not checked.
    pub account_id: Option<String>,
    /// The wait the last [`WatchOutcome::GoalResume`] handed out.
    pub goal_resume: Option<GoalResumeWait>,
    pub on_activity: Option<Rc<dyn Fn(&str)>>,
    pub logger: Option<Rc<dyn WorkflowLogger>>,
}

/// The session's bus events and the timers, as one wake-up. Dropping it unsubscribes.
struct Waker {
    state: Rc<WakerState>,
    clock: Rc<dyn Clock>,
    signal: AbortSignal,
    bus: Subscription,
    on_abort: u64,
}

#[derive(Default)]
struct WakerState {
    dirty: Cell<bool>,
    wake: RefCell<Option<Box<dyn FnOnce()>>>,
}

impl WakerState {
    fn fire(&self) {
        let wake = self.wake.take();
        match wake {
            Some(wake) => wake(),
            None => self.dirty.set(true),
        }
    }
}

impl Waker {
    fn new(api: &dyn DaemonApi, session_id: &str, clock: Rc<dyn Clock>, signal: AbortSignal) -> Self {
        let state = Rc::<WakerState>::default();
        let (woken, id) = (state.clone(), session_id.to_owned());
        let bus = api.subscribe(Rc::new(move |event| {
            if event.channel == "sessions" && json::get_str(&event.payload, &["id"]) == Some(id.as_str()) {
                woken.fire();
            }
            Ok(())
        }));
        let woken = state.clone();
        let on_abort = signal.on_abort(move |_| woken.fire());
        Self { state, clock, signal, bus, on_abort }
    }

    /// Resolves on the next event about the session, after `ms`, or on abort: at once when one already came.
    async fn wait(&self, ms: f64) {
        if self.state.dirty.get() || self.signal.aborted() {
            self.state.dirty.set(false);
            return;
        }
        let woken = Deferred::new();
        let promise = woken.promise();
        let (state, elapsed) = (self.state.clone(), woken.clone());
        let timer = self.clock.set_timeout(
            Box::new(move || {
                drop(state.wake.take());
                elapsed.resolve(());
            }),
            num::max(0.0, ms) as i64,
        );
        self.state.wake.replace(Some(Box::new(move || {
            timer.cancel();
            woken.resolve(());
        })));
        promise.await;
    }
}

impl Drop for Waker {
    fn drop(&mut self) {
        self.bus.off();
        self.signal.off(self.on_abort);
        let wake = self.state.wake.take();
        if let Some(wake) = wake {
            wake();
        }
    }
}

/// One read of a session. `summary` and `snapshot` are both set, or neither and `gone`.
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub summary: Option<SessionSummary>,
    pub snapshot: Option<ThreadSnapshotPayload>,
    /// The session is no longer listed (closed).
    pub gone: bool,
}

/// One read of the session's summary and thread. A failed read is no observation (`None`), never a verdict.
pub async fn observe(api: &dyn DaemonApi, session_id: &str, logger: Option<&dyn WorkflowLogger>) -> Option<Observation> {
    let read_failed = |what: &str, error: Error| {
        if let Some(logger) = logger {
            logger.debug(&format!("agent watch: {what} read failed"), json!({ "sessionId": session_id, "error": error.to_string() }));
        }
    };
    let summary = match list_sessions(api, None).await {
        Ok(sessions) => sessions.into_iter().find(|s| s.id == session_id),
        Err(error) => {
            read_failed("session list", error);
            return None;
        }
    };
    if summary.is_none() {
        return Some(Observation { summary: None, snapshot: None, gone: true });
    }
    match read_thread(api, session_id).await {
        Ok(snapshot) => Some(Observation { summary, snapshot: Some(snapshot), gone: false }),
        Err(error) => {
            read_failed("thread", error);
            None
        }
    }
}

/// Nothing is in flight: no active turn, no pending request, no queued or running turn, no background liveness, no continuing goal:
/// the conditions the host's `identity_switch_refusal` reads, as far as the summary and the thread show them.
fn is_idle(obs: &Observation) -> bool {
    let (Some(s), Some(snap)) = (&obs.summary, &obs.snapshot) else { return false };
    let open = |state: TurnState| matches!(state, TurnState::Running | TurnState::Pending);
    let busy = |status: ThreadSessionStatus| matches!(status, ThreadSessionStatus::Running | ThreadSessionStatus::Starting);
    if s.chat_session_status.is_some_and(busy) {
        return false;
    }
    if s.latest_turn.as_ref().and_then(Option::as_ref).is_some_and(|turn| open(turn.state)) {
        return false;
    }
    if s.has_pending_approvals == Some(true) || s.has_pending_user_input == Some(true) || s.background_liveness.flatten().is_some() {
        return false;
    }
    if s.goal.as_ref().and_then(Option::as_ref).is_some_and(|goal| goal.continuing) {
        return false;
    }
    // A busy account switch fences the chat's turns until it ends (`agent-chat/busy-switch.ts`).
    if switch_in_flight(s).is_some() {
        return false;
    }
    let head = &snap.head.session;
    if head.active_turn_id.is_some() || busy(head.status) {
        return false;
    }
    if snap.turns.last().is_some_and(|turn| open(turn.state)) {
        return false;
    }
    snap.pending.approvals.is_empty() && snap.pending.user_inputs.is_empty()
}

/// One row of the thread, unslimmed, as the host wrote it; null when the answer names none.
async fn read_item(api: &dyn DaemonApi, session_id: &str, item_id: &str) -> Result<Value> {
    let res = api.request(DaemonMethod::Get, &agent_chat_routes::item(session_id, item_id), DaemonRequestOptions::default()).await?;
    let mut body: Value = expect_ok(res)?;
    if body.is_null() {
        return Err(Error::type_error("Cannot destructure property 'item' of the thread item response as it is null."));
    }
    Ok(body.get_mut("item").map(Value::take).unwrap_or_default())
}

/// The newest proposed plan the thread has not implemented yet, whole (read past the wire cap when cut). With a baseline, only one
/// proposed after it: a plan an earlier block left is not this block's.
pub async fn actionable_plan_markdown(
    api: &dyn DaemonApi,
    session_id: &str,
    snap: &ThreadSnapshotPayload,
    baseline: Option<&AgentBaseline>,
) -> Option<String> {
    let after = baseline.map(|baseline| items_after_baseline(&snap.items, baseline));
    for item in after.as_deref().unwrap_or(&snap.items).iter().rev() {
        let item = match item {
            ThreadItem::Message(item) => {
                if item.role == ThreadMessageRole::User && is_plan_implementation_message(&item.text) {
                    return None;
                }
                continue;
            }
            ThreadItem::Activity(item) => item,
        };
        if item.activity_kind != "turn.proposed.completed" {
            continue;
        }
        let whole = if json::get_bool(&item.payload, &["truncated"]) == Some(true) {
            // Unreadable: the slimmed text is still a plan to implement.
            read_item(api, session_id, &item.id).await.ok()
        } else {
            None
        };
        let payload = match &whole {
            Some(whole) if json::get_str(whole, &["kind"]) == Some("activity") => whole.get("payload"),
            Some(_) => None,
            None => Some(&item.payload),
        };
        let markdown = payload.and_then(|payload| json::get_str(payload, &["planMarkdown"])).unwrap_or_default();
        return (!str16::trim(markdown).is_empty()).then(|| markdown.to_owned());
    }
    None
}

/// The answers an unattended block gives, by question id: a custom answer where allowed, else "(Recommended)", else the first
/// option.
pub fn autonomous_answers(request: &PendingUserInput) -> Map<String, Value> {
    let mut answers = Map::new();
    for q in &request.questions {
        let option = if q.allow_custom_answer == Some(true) {
            None
        } else {
            q.options.iter().find(|o| rt::re!(r"\(recommended\)", "i").test(&o.label)).or_else(|| q.options.first())
        };
        let answer = match option {
            None => AUTONOMOUS_ANSWER.into(),
            Some(option) => {
                let value = option.value.as_ref().unwrap_or(&option.label);
                if q.multi_select == Some(true) { json!([value]) } else { json!(value) }
            }
        };
        answers.insert(q.id.clone(), answer);
    }
    answers
}

/// An approval is accepted (a one-shot grant, never "always": OpenCode's is directory-wide).
pub fn autonomous_decision(request: &PendingApproval) -> String {
    let offered: Vec<_> = request.options.iter().flatten().map(|o| o.decision).collect();
    let decision = match offered.first() {
        Some(first) if !offered.contains(&ApprovalDecision::Accept) => {
            offered.iter().find(|d| **d == ApprovalDecision::AcceptForSession).unwrap_or(first)
        }
        _ => &ApprovalDecision::Accept,
    };
    decision.as_str().to_owned()
}

fn turn_failed(state: Option<TurnState>) -> bool {
    is_settled(state) && state != Some(TurnState::Completed)
}

/// The busy account switch in flight on the chat.
fn switch_in_flight(s: &SessionSummary) -> Option<&ChatBusySwitchState> {
    s.account_switch.as_ref()?.as_ref()
}

fn last_turn_id(snap: &ThreadSnapshotPayload) -> Option<&str> {
    snap.turns.last()?.turn_id.as_deref()
}

/// The account the thread's news is about: the one its newest failure row after the baseline was written under (a switch row after it
/// names the account it left), else the one the chat runs on.
fn reported_account(snap: &ThreadSnapshotPayload, baseline: &AgentBaseline) -> String {
    let named = |account_id: &str| json::non_empty(Some(account_id)).unwrap_or(SYSTEM_ACCOUNT_ID).to_owned();
    let after = items_after_baseline(&snap.items, baseline);
    let mut account_id = snap.head.account_id.as_str();
    for item in after.iter().rev().filter_map(ThreadItem::as_activity) {
        if failure_reason_of_activity(item).is_some() {
            return named(account_id);
        }
        if item.activity_kind == IDENTITY_CHANGED_ACTIVITY_KIND {
            account_id = json::get_str(&item.payload, &["previousAccountId"]).unwrap_or_default();
        }
    }
    named(&snap.head.account_id)
}

/// Watches a session until something needs doing, the work is done, the deadline passes or the run is cancelled.
pub async fn watch_agent(input: WatchInput) -> WatchOutcome {
    let WatchInput { api, session_id, baseline, clock, signal, .. } = &input;
    let api = api.as_ref();
    let waker = Waker::new(api, session_id, clock.clone(), signal.clone());
    let deadline_at = input.deadline_at.get_time();
    let mut done_since: Option<f64> = None;
    let mut done_key = None;
    let mut monitor_since: Option<f64> = None;
    // Background work this watch saw running, and when it was first seen gone (`background_ended_at`).
    let mut saw_background = false;
    let mut background_gone_at: Option<f64> = None;
    // What the caller persisted; a difference from it is handed out.
    let held_goal = &input.goal_resume;
    let mut goal_resume = held_goal.clone();
    let mut last_activity: Option<String> = None;
    let mut last_activity_at = f64::NEG_INFINITY;
    loop {
        if signal.aborted() {
            return WatchOutcome::Cancelled;
        }
        let now = clock.now().get_time();
        if now >= deadline_at {
            return WatchOutcome::Timeout;
        }
        let obs = observe(api, session_id, input.logger.as_deref()).await;
        if signal.aborted() {
            return WatchOutcome::Cancelled;
        }
        let mut next_wake = now + REREAD_MS;
        if obs.as_ref().is_some_and(|obs| obs.gone) {
            return WatchOutcome::Closed;
        }
        if let Some(switch) = obs.as_ref().and_then(|obs| obs.summary.as_ref()).and_then(switch_in_flight) {
            done_since = None;
            done_key = None;
            monitor_since = None;
            goal_resume = (switch.goal == Some(ChatBusySwitchGoal::Continuing)).then(|| GoalResumeWait {
                until: Date::new(clock.now().get_time() + GOAL_RESUME_MS).to_iso_string().unwrap_or_default(),
                turn_id: obs.as_ref().and_then(|obs| last_turn_id(obs.snapshot.as_ref()?)).map(str::to_owned),
            });
            // Its end moves with the switch: handed out again only once the switch is over.
            if goal_resume.as_ref().map(|wait| &wait.turn_id) != held_goal.as_ref().map(|wait| &wait.turn_id) {
                return WatchOutcome::GoalResume { wait: goal_resume };
            }
        } else if let Some(Observation { summary: Some(s), snapshot: Some(snap), .. }) = &obs {
            let at = clock.now().get_time();

            // Before any other answer: the caller would watch on with the end this wait had when the switch began.
            let goal_paused =
                s.chat.goal.as_ref().and_then(Option::as_ref).is_some_and(|goal| goal.status == AgentGoalStatus::Paused && !goal.continuing);
            goal_resume =
                goal_resume.filter(|wait| at < date::parse(&wait.until) && goal_paused && last_turn_id(snap) == wait.turn_id.as_deref());
            if goal_resume != *held_goal {
                return WatchOutcome::GoalResume { wait: goal_resume };
            }

            if let Some(expected) = &input.account_id {
                let account_id = reported_account(snap, baseline);
                if account_id != *expected {
                    return WatchOutcome::Account { account_id };
                }
            }

            if let Some(failure) = failure_after_baseline(snap, baseline) {
                return WatchOutcome::Failure { failure };
            }

            if let Some(request) = snap.pending.user_inputs.iter().find(|r| !input.handled.contains(&r.request_id)) {
                return WatchOutcome::Question { request: request.clone() };
            }
            if let Some(request) = snap.pending.approvals.iter().find(|r| !input.handled.contains(&r.request_id)) {
                return WatchOutcome::Approval { request: request.clone() };
            }

            if s.background_liveness.flatten().is_some() {
                saw_background = true;
                background_gone_at = None;
            } else if saw_background && background_gone_at.is_none() {
                background_gone_at = Some(at);
            }

            let rung = resolve_chat_activity(s).rung;
            let latest = s.latest_turn.as_ref().and_then(Option::as_ref);
            let new_turn = is_new_turn(latest, &baseline.turn);
            let snap_quiet = snap.head.session.active_turn_id.is_none()
                && snap.pending.approvals.is_empty()
                && snap.pending.user_inputs.is_empty()
                && snap
                    .turns
                    .last()
                    .is_some_and(|last| is_settled(Some(last.state)) && latest.is_some_and(|latest| latest.turn_id == last.turn_id));

            if rung == ChatActivityRung::PlanReady
                && new_turn
                && snap_quiet
                && let Some(markdown) = actionable_plan_markdown(api, session_id, snap, Some(baseline)).await
            {
                return WatchOutcome::Plan { markdown };
            }

            if rung != ChatActivityRung::GoalContinuing {
                // A session that reads `error` (while the thread agrees) ends the block, unless it already read `error` before this
                // block's command and nothing new has settled since.
                let session_error =
                    s.chat_session_status == Some(ThreadSessionStatus::Error) && snap.head.session.status == ThreadSessionStatus::Error;
                let latest_state = latest.map(|latest| latest.state);
                // The summary may still name the turn a switch stopped when the thread already has the one that continues.
                let thread_agrees = snap.turns.last().is_none_or(|last| turn_failed(Some(last.state)));
                let failed_turn = new_turn && goal_resume.is_none() && turn_failed(latest_state) && thread_agrees;
                if failed_turn || (session_error && (new_turn || baseline.session_status.as_deref() != Some("error"))) {
                    return WatchOutcome::Failed { message: agent_error_message(Some(snap), baseline) };
                }
            }

            let completed = latest.filter(|latest| new_turn && goal_resume.is_none() && latest.state == TurnState::Completed && snap_quiet);
            match completed {
                Some(latest) if matches!(rung, ChatActivityRung::Completed | ChatActivityRung::PlanReady) => {
                    monitor_since = None;
                    let key = Some((latest.turn_id.clone(), latest.completed_at.clone()));
                    let since = match done_since {
                        Some(since) if done_key == key => since,
                        _ => {
                            done_key = key;
                            at
                        }
                    };
                    done_since = Some(since);
                    let ended_at = background_ended_at(snap, baseline, background_gone_at);
                    let completed_at = latest.completed_at.as_deref().map_or(f64::NAN, date::parse);
                    // An unreadable `completed_at` (NaN) may be before the work's end.
                    let wake_may_come = ended_at.is_some_and(|ended_at| completed_at.is_nan() || completed_at < ended_at);
                    let quiet = if wake_may_come { WAKE_QUIET_MS } else { QUIET_MS };
                    if at - since >= quiet {
                        return WatchOutcome::Done;
                    }
                    next_wake = next_wake.min(since + quiet);
                }
                Some(_) if rung == ChatActivityRung::Monitoring && input.when_only_watch_loops_remain == AgentWatchLoopsPolicy::Finish => {
                    done_since = None;
                    done_key = None;
                    let since = *monitor_since.get_or_insert(at);
                    if at - since >= MONITOR_GRACE_MS {
                        return WatchOutcome::Done;
                    }
                    next_wake = next_wake.min(since + MONITOR_GRACE_MS);
                }
                _ => {
                    done_since = None;
                    done_key = None;
                    monitor_since = None;
                }
            }

            let line = activity_line(snap);
            if let Some(text) = line.as_deref().filter(|text| !text.is_empty())
                && line != last_activity
                && at - last_activity_at >= ACTIVITY_THROTTLE_MS
            {
                last_activity_at = at;
                if let Some(on_activity) = &input.on_activity {
                    on_activity(text);
                }
                last_activity = line;
            }
        }
        // An unreadable deadline (NaN) wakes at once, as in JS.
        next_wake = num::min(next_wake, deadline_at);
        waker.wait(next_wake - clock.now().get_time()).await;
    }
}

/// When background work last ended, as far as this block can tell: the newest `task.completed` row after the baseline (a subagent's or
/// a background shell's end: the thread says so, across a daemon restart too), or the moment this watch first saw the session's
/// background liveness gone. `None` when neither says background work ended.
fn background_ended_at(snap: &ThreadSnapshotPayload, baseline: &AgentBaseline, watched_gone_at: Option<f64>) -> Option<f64> {
    let mut latest = watched_gone_at;
    for item in items_after_baseline(&snap.items, baseline) {
        if item.as_activity().is_none_or(|item| item.activity_kind != "task.completed") {
            continue;
        }
        let t = date::parse(item.created_at());
        if t.is_finite() && latest.is_none_or(|latest| t > latest) {
            latest = Some(t);
        }
    }
    latest
}

/// What [`wait_for_idle`] waits on.
#[derive(Clone)]
pub struct WaitForIdleInput {
    pub api: Rc<dyn DaemonApi>,
    pub session_id: String,
    pub clock: Rc<dyn Clock>,
    pub signal: AbortSignal,
    pub until: Date,
    pub logger: Option<Rc<dyn WorkflowLogger>>,
}

rt::string_enum! {
    /// What [`wait_for_idle`] ends on.
    pub enum IdleWaitResult {
        Idle = "idle",
        Closed = "closed",
        Timeout = "timeout",
        Cancelled = "cancelled",
    }
}

/// Waits until nothing of the session is in flight, it closes, `until` passes or the signal aborts.
pub async fn wait_for_idle(input: WaitForIdleInput) -> IdleWaitResult {
    let waker = Waker::new(input.api.as_ref(), &input.session_id, input.clock.clone(), input.signal.clone());
    let until = input.until.get_time();
    loop {
        if input.signal.aborted() {
            return IdleWaitResult::Cancelled;
        }
        let obs = observe(input.api.as_ref(), &input.session_id, input.logger.as_deref()).await;
        if obs.as_ref().is_some_and(|obs| obs.gone) {
            return IdleWaitResult::Closed;
        }
        if obs.as_ref().is_some_and(is_idle) {
            return IdleWaitResult::Idle;
        }
        let now = input.clock.now().get_time();
        if now >= until {
            return IdleWaitResult::Timeout;
        }
        waker.wait(num::min(REREAD_MS, until - now)).await;
    }
}

#[cfg(test)]
#[path = "watch_test.rs"]
mod watch_test;
