//! Port of apps/daemon/src/mcp/wait.test.ts
use super::{
    AttentionWaitResult, TurnBaseline, TurnOutcome, TurnWaitResult, WaitForAttentionOptions, WaitForTurnOptions, WaitWhileWorkingOptions, WatchScope, WorkReportTurn, WorkState,
    turn_baseline, wait_for_attention, wait_for_turn, wait_while_working,
};
use orq_api_5::api_pkg::{RegistryKind, SessionActivity, SessionActivityState, SessionAttention, SessionStatus, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatGoalSummary, AgentGoalStatus, LatestTurnSummary, ThreadHead, ThreadMessageItem, ThreadMessageRole, ThreadSessionState, ThreadSessionStatus,
    ThreadSnapshotPayload, Turn, TurnState,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures::{chat_summary, head, message, shell_summary, snapshot, stamp, turn};
use orq_mcp_3::mcp::testing::{FakeDaemonApi, bus_event};
use orq_mcp_catalog_1::mcp::catalog::contract::NowFn;
use rt::abort::{AbortController, AbortSignal};
use rt::promise::after_microtasks;
use rt::{Promise, Result, json, time};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

type Api = Rc<FakeDaemonApi>;

const SESSIONS: &str = "/api/sessions";

fn now() -> NowFn {
    Rc::new(time::now_ms)
}

/// `setImmediate`: every read of the fake API settles first.
async fn immediate() {
    after_microtasks(20).await;
}

/// Let the fake API's reads settle before advancing the watch's timer.
async fn elapse<T: Clone>(pending: Promise<T>, ms: u64) -> T {
    immediate().await;
    time::advance(ms).await;
    pending.await
}

fn list(sessions: impl IntoIterator<Item = SessionSummary>) -> DaemonResponse {
    DaemonResponse { status: 200, body: json::to_value(&sessions.into_iter().collect::<Vec<_>>()) }
}

fn listing(sessions: impl IntoIterator<Item = SessionSummary>) -> Api {
    FakeDaemonApi::new().on(DaemonMethod::Get, SESSIONS, list(sessions))
}

fn updated(api: &Api, s: &SessionSummary) {
    api.emit(&bus_event("session.updated", s));
}

fn activity_event(api: &FakeDaemonApi, id: &str, activity: &SessionActivity) {
    api.emit(&bus_event("session.activity", json!({ "id": id, "activity": activity })));
}

fn wait_turn(api: &Api, baseline: TurnBaseline, timeout_ms: f64) -> Promise<Result<TurnWaitResult>> {
    let api = api.clone();
    let opts = WaitForTurnOptions { timeout_ms, signal: AbortSignal::never(), now: now() };
    rt::spawn(async move { wait_for_turn(&*api, "c1", &baseline, opts).await })
}

fn wait_attention_until(api: &Api, scope: WatchScope, after: &str, timeout_ms: f64, signal: AbortSignal) -> Promise<Result<AttentionWaitResult>> {
    let api = api.clone();
    let opts = WaitForAttentionOptions { scope, after: after.to_owned(), timeout_ms, signal, now: now() };
    rt::spawn(async move { wait_for_attention(&*api, opts).await })
}

fn wait_attention(api: &Api, scope: WatchScope, after: &str, timeout_ms: f64) -> Promise<Result<AttentionWaitResult>> {
    wait_attention_until(api, scope, after, timeout_ms, AbortSignal::never())
}

fn latest(turn_id: Option<&str>, state: TurnState, started: Option<i64>, completed: Option<i64>) -> Option<Option<LatestTurnSummary>> {
    Some(Some(LatestTurnSummary { turn_id: turn_id.map(str::to_owned), state, started_at: started.map(stamp), completed_at: completed.map(stamp), origin: rt::Origin::new() }))
}

fn with(mut s: SessionSummary, over: impl FnOnce(&mut SessionSummary)) -> SessionSummary {
    over(&mut s);
    s
}

fn chat(over: impl FnOnce(&mut SessionSummary)) -> SessionSummary {
    with(chat_summary(), over)
}

fn working() -> SessionActivity {
    SessionActivity { state: SessionActivityState::Working, attention: None, last_output_at: None, needs_attention_at: Some(None) }
}

/// An idle, finished activity stamped `n`.
fn finished(n: i64) -> SessionActivity {
    SessionActivity {
        state: SessionActivityState::Idle,
        attention: Some(SessionAttention::Finished),
        last_output_at: None,
        needs_attention_at: Some(Some(stamp(n))),
    }
}

fn running(over: impl FnOnce(&mut SessionSummary)) -> SessionSummary {
    let base = chat(|s| {
        s.chat_session_status = Some(ThreadSessionStatus::Running);
        s.activity = Some(working());
        s.latest_turn = latest(Some("t2"), TurnState::Running, Some(2), None);
    });
    with(base, over)
}

fn done(over: impl FnOnce(&mut SessionSummary)) -> SessionSummary {
    let base = chat(|s| {
        s.latest_turn = latest(Some("t2"), TurnState::Completed, Some(2), Some(3));
        s.activity = Some(finished(3));
    });
    with(base, over)
}

/// A finished tab `id` stamped `n`.
fn done_at(id: &str, n: i64) -> SessionSummary {
    done(|s| {
        s.id = id.into();
        s.activity = Some(finished(n));
    })
}

fn named(id: &'static str) -> impl FnOnce(&mut SessionSummary) {
    move |s| s.id = id.into()
}

fn same(_: &mut SessionSummary) {}

fn ids(result: &AttentionWaitResult) -> Vec<&str> {
    result.sessions.iter().map(|s| s.id.as_str()).collect()
}

fn sorted_ids(result: &AttentionWaitResult) -> Vec<&str> {
    let mut ids = ids(result);
    ids.sort_unstable();
    ids
}

fn assert_not_found<T: std::fmt::Debug>(result: Result<T>) {
    assert_eq!(result.unwrap_err().code(), Some("SESSION_NOT_FOUND"));
}

/// waitForTurn: a new turn completing after the baseline, a pending question, a plan, an error, and a steer
#[rt::test(paused)]
async fn wait_for_turn_ends_on_a_completion_a_question_a_plan_an_error_and_a_steer() {
    time::mock_now(0);
    let idle = chat_summary();
    let base = turn_baseline(&idle);
    let api = listing([idle]);
    let p = wait_turn(&api, base.clone(), 5_000.0);
    immediate().await;
    updated(&api, &chat(|s| s.latest_turn = latest(None, TurnState::Pending, None, None)));
    updated(&api, &running(same));
    updated(&api, &done(same));
    assert_eq!(p.await.unwrap().outcome, TurnOutcome::Completed);
    let q = listing([running(|s| s.has_pending_user_input = Some(true))]);
    assert_eq!(wait_turn(&q, base.clone(), 5_000.0).await.unwrap().outcome, TurnOutcome::NeedsInput);
    let plan = listing([done(|s| s.has_actionable_proposed_plan = Some(true))]);
    assert_eq!(wait_turn(&plan, base.clone(), 5_000.0).await.unwrap().outcome, TurnOutcome::PlanReady);
    let err = listing([chat(|s| s.chat_session_status = Some(ThreadSessionStatus::Error))]);
    assert_eq!(wait_turn(&err, base, 5_000.0).await.unwrap().outcome, TurnOutcome::Failed);
    let steer = listing([running(same)]);
    let sp = wait_turn(&steer, turn_baseline(&running(same)), 5_000.0);
    immediate().await;
    updated(&steer, &done(|s| s.latest_turn = latest(Some("t2"), TurnState::Interrupted, Some(2), Some(4))));
    assert_eq!(sp.await.unwrap().outcome, TurnOutcome::Interrupted);
}

/// waitForTurn: an error the session showed before the message (a failed CLI start) is not this message's outcome
#[rt::test(paused)]
async fn wait_for_turn_ignores_an_error_shown_before_the_message() {
    time::mock_now(0);
    // The earlier start failed: no turn id, interrupted, the session in error.
    let errored_with = |latest_turn| {
        chat(|s| {
            s.chat_session_status = Some(ThreadSessionStatus::Error);
            s.latest_turn = latest_turn;
        })
    };
    let errored = errored_with(latest(None, TurnState::Interrupted, None, Some(1)));
    let api = listing([errored.clone()]);
    let p = wait_turn(&api, turn_baseline(&errored), 5_000.0);
    immediate().await;
    // Still the old error, then this message's pending row (the status not caught up yet): no verdict.
    updated(&api, &errored);
    updated(&api, &errored_with(latest(None, TurnState::Pending, None, None)));
    updated(&api, &running(same));
    updated(&api, &done(same));
    assert_eq!(p.await.unwrap().outcome, TurnOutcome::Completed);

    // This message's own start failing again settles a new failed start: that is its failure.
    let again = listing([errored.clone()]);
    let q = wait_turn(&again, turn_baseline(&errored), 5_000.0);
    immediate().await;
    updated(&again, &errored_with(latest(None, TurnState::Interrupted, None, Some(5))));
    assert_eq!(q.await.unwrap().outcome, TurnOutcome::Failed);

    // Without a moving turn the old error never ends the wait.
    let stuck = listing([errored.clone()]);
    assert_eq!(elapse(wait_turn(&stuck, turn_baseline(&errored), 20.0), 20).await.unwrap().outcome, TurnOutcome::Timeout);
}

/// waitForTurn: the baseline turn itself never counts, a timeout reports timeout, a closed session throws
#[rt::test(paused)]
async fn wait_for_turn_never_counts_the_baseline_turn_times_out_and_fails_on_a_close() {
    time::mock_now(0);
    let api = listing([chat_summary()]);
    let r = elapse(wait_turn(&api, turn_baseline(&chat_summary()), 20.0), 20).await.unwrap();
    assert_eq!(r.outcome, TurnOutcome::Timeout);
    let gone = listing([chat_summary()]);
    let p = wait_turn(&gone, turn_baseline(&chat_summary()), 5_000.0);
    immediate().await;
    gone.emit(&bus_event("session.closed", json!({ "id": "c1" })));
    assert_not_found(p.await);
}

/// waitForAttention: cursor semantics, immediate return, settle window collects siblings, timeout
#[rt::test(paused)]
async fn wait_for_attention_cursor_settle_window_and_timeout() {
    time::mock_now(0);
    let api = listing([done(same)]);
    let first = elapse(wait_attention(&api, WatchScope::all(), &stamp(0), 5_000.0), 300).await.unwrap();
    assert_eq!((ids(&first), first.cursor.clone(), first.timed_out), (vec!["c1"], stamp(3), false));
    let again = elapse(wait_attention(&api, WatchScope::all(), &first.cursor, 20.0), 20).await.unwrap();
    assert_eq!(again, AttentionWaitResult { sessions: Vec::new(), cursor: stamp(3), timed_out: true });
    let reads = Cell::new(0);
    let two = FakeDaemonApi::new().on_fn(DaemonMethod::Get, SESSIONS, move |_| {
        reads.set(reads.get() + 1);
        Ok(if reads.get() == 1 { list([running(same), running(named("c2"))]) } else { list([done_at("c1", 7), done_at("c2", 7)]) })
    });
    let p = wait_attention(&two, WatchScope::select(|s| s.kind == RegistryKind::AgentChat), &stamp(3), 5_000.0);
    immediate().await;
    activity_event(&two, "c1", &finished(7));
    let r = elapse(p, 300).await.unwrap();
    assert_eq!(sorted_ids(&r), ["c1", "c2"], "the settle window re-read picked up the sibling");
    assert_eq!(r.cursor, stamp(7));
}

/// waitForTurn: every event is evaluated, so a completion followed at once by the next turn is still reported
#[rt::test(paused)]
async fn wait_for_turn_evaluates_every_event() {
    time::mock_now(0);
    let api = listing([chat_summary()]);
    let p = wait_turn(&api, turn_baseline(&chat_summary()), 5_000.0);
    immediate().await;
    updated(&api, &done(same));
    updated(&api, &running(|s| s.latest_turn = latest(Some("t3"), TurnState::Running, Some(4), None)));
    let r = p.await.unwrap();
    assert_eq!(r.outcome, TurnOutcome::Completed);
    let summary = r.summary.unwrap();
    assert_eq!(summary.latest_turn.as_ref().unwrap().as_ref().unwrap().turn_id.as_deref(), Some("t2"), "the summary is the one that settled");
}

/// waitForTurn: a plan-ready baseline (implement_plan) does not count until the latest turn moves past it
#[rt::test(paused)]
async fn wait_for_turn_a_plan_ready_baseline_does_not_count() {
    time::mock_now(0);
    // The daemon's summary moves only on the host poll, so the first read after posting still shows the plan being implemented.
    let planned = chat(|s| s.has_actionable_proposed_plan = Some(true));
    let api = listing([planned.clone()]);
    let p = wait_turn(&api, turn_baseline(&planned), 5_000.0);
    immediate().await;
    updated(&api, &running(same));
    updated(&api, &done(same));
    assert_eq!(p.await.unwrap().outcome, TurnOutcome::Completed);
}

/// an exited terminal keeps its finished attention through summaries that omit activity (a rename, the settle re-read)
#[rt::test(paused)]
async fn an_exited_terminal_keeps_its_attention_through_summaries_without_activity() {
    time::mock_now(0);
    // The daemon drops `activity` from an exited tab's summary and stamps `finished` on the bus after `session.exited`.
    let live = with(shell_summary(), |s| {
        s.id = "s1".into();
        s.activity = Some(SessionActivity { last_output_at: Some(stamp(1)), ..working() });
    });
    let exited = with(live.clone(), |s| {
        s.status = SessionStatus::Exited;
        s.exit_code = Some(0);
        s.activity = None;
    });
    let (reads, after) = (Cell::new(0), exited.clone());
    let api = FakeDaemonApi::new().on_fn(DaemonMethod::Get, SESSIONS, move |_| {
        reads.set(reads.get() + 1);
        Ok(list([if reads.get() == 1 { live.clone() } else { after.clone() }]))
    });
    let p = wait_attention(&api, WatchScope::all(), &stamp(2), 1_000.0);
    immediate().await;
    api.emit(&bus_event("session.exited", &exited));
    activity_event(&api, "s1", &SessionActivity { last_output_at: Some(stamp(1)), ..finished(5) });
    updated(&api, &with(exited, |s| s.title = "renamed".into()));
    let r = elapse(p, 300).await.unwrap();
    assert_eq!((ids(&r), r.cursor.clone()), (vec!["s1"], stamp(5)));
}

/// aborting an attention wait during settling releases the subscription; cursor offsets denote instants
#[rt::test(paused)]
async fn aborting_during_settling_releases_the_subscription_and_offsets_denote_instants() {
    time::mock_now(0);
    let api = listing([done(same)]);
    let ac = AbortController::new();
    let p = wait_attention_until(&api, WatchScope::all(), &stamp(0), 5_000.0, ac.signal());
    immediate().await;
    ac.abort();
    assert_eq!(p.await.unwrap().sessions, []);
    assert_eq!(api.listener_count(), 0);
    let r = elapse(wait_attention(&api, WatchScope::all(), "2026-09-22T02:00:02+02:00", 5_000.0), 300).await.unwrap();
    assert_eq!((ids(&r), r.cursor.clone()), (vec!["c1"], stamp(3)));
    let same_instant = elapse(wait_attention(&api, WatchScope::all(), "2026-09-22T02:00:03+02:00", 1.0), 1).await.unwrap();
    assert_eq!(same_instant.sessions, []);
}

/// a late session.exited cannot bring a closed tab back into the watch
#[rt::test(paused)]
async fn a_late_exit_cannot_bring_a_closed_tab_back() {
    time::mock_now(0);
    let api = listing([running(same), running(named("c2"))]);
    let pending = wait_attention(&api, WatchScope::all(), &stamp(3), 5_000.0);
    immediate().await;
    api.emit(&bus_event("session.closed", json!({ "id": "c1" })));
    let closed = with(done_at("c1", 9), |s| {
        s.status = SessionStatus::Exited;
        s.exit_code = Some(0);
    });
    let sibling = done_at("c2", 8);
    api.emit(&bus_event("session.exited", &closed));
    api.on(DaemonMethod::Get, SESSIONS, list([closed, sibling.clone()]));
    updated(&api, &sibling);
    let result = elapse(pending, 300).await.unwrap();
    assert_eq!((ids(&result), result.cursor.clone()), (vec!["c2"], stamp(8)));
}

/// activity published during the initial list read is preserved, with the newest stamp winning
#[rt::test(paused)]
async fn activity_published_during_the_initial_read_is_preserved() {
    time::mock_now(0);
    let api = FakeDaemonApi::new();
    let bus: Weak<FakeDaemonApi> = Rc::downgrade(&api);
    api.on_fn(DaemonMethod::Get, SESSIONS, move |_| {
        let api = bus.upgrade().unwrap();
        activity_event(&api, "c1", &finished(9));
        activity_event(&api, "c2", &finished(2));
        Ok(list([running(same), done_at("c2", 4)]))
    });
    let r = elapse(wait_attention(&api, WatchScope::all(), &stamp(0), 5_000.0), 300).await.unwrap();
    let mut stamps: Vec<_> = r.sessions.iter().map(|s| (s.id.clone(), s.activity.clone().unwrap().needs_attention_at.flatten().unwrap())).collect();
    stamps.sort();
    assert_eq!(stamps, [("c1".to_owned(), stamp(9)), ("c2".to_owned(), stamp(4))]);
    assert_eq!(r.cursor, stamp(9));
}

/// Not in the TS suite: TS only casts the event, so a state this build does not know never hides the attention beside it.
#[rt::test(paused)]
async fn an_activity_with_an_unknown_state_keeps_its_attention() {
    time::mock_now(0);
    let api = listing([running(same)]);
    let p = wait_attention(&api, WatchScope::all(), &stamp(5), 5_000.0);
    immediate().await;
    api.on(DaemonMethod::Get, SESSIONS, list([chat(|s| s.activity = None)]));
    let activity = json!({ "state": "compacting", "attention": "finished", "lastOutputAt": null, "needsAttentionAt": stamp(7) });
    api.emit(&bus_event("session.activity", json!({ "id": "c1", "activity": activity })));
    let r = elapse(p, 300).await.unwrap();
    assert_eq!((ids(&r), r.cursor.clone(), r.timed_out), (vec!["c1"], stamp(7), false));
}

/// a sibling stamped while the settle window's re-read is in flight is still collected
#[rt::test(paused)]
async fn a_sibling_stamped_during_the_settle_re_read_is_collected() {
    time::mock_now(0);
    // The host poll stamps every session it touches with one needsAttentionAt: a sibling missed here would also miss the next call,
    // whose `after` is that same stamp.
    let api = FakeDaemonApi::new();
    let bus: Weak<FakeDaemonApi> = Rc::downgrade(&api);
    let reads = Cell::new(0);
    api.on_fn(DaemonMethod::Get, SESSIONS, move |_| {
        reads.set(reads.get() + 1);
        if reads.get() == 2 {
            activity_event(&bus.upgrade().unwrap(), "c2", &finished(7));
        }
        Ok(list([done_at("c1", 7), running(named("c2"))]))
    });
    let r = elapse(wait_attention(&api, WatchScope::all(), &stamp(5), 5_000.0), 300).await.unwrap();
    assert_eq!(sorted_ids(&r), ["c1", "c2"]);
    assert_eq!(r.cursor, stamp(7));
}

/// a single-session wait ends with SESSION_NOT_FOUND when its session closes, or is already gone at the first read
#[rt::test(paused)]
async fn a_single_session_wait_fails_when_its_session_closes_or_is_gone() {
    time::mock_now(0);
    // Closed between the caller's lookup and the wait's first read: no close event ever reaches the wait.
    let gone = listing([shell_summary()]);
    assert_not_found(wait_turn(&gone, turn_baseline(&chat_summary()), 5_000.0).await);
    let one = |api: &Api| wait_attention(api, WatchScope::Session("c1".into()), &stamp(5), 5_000.0);
    assert_not_found(one(&gone).await);
    let closing = listing([chat_summary(), chat(named("c2"))]);
    let p = one(&closing);
    immediate().await;
    closing.emit(&bus_event("session.closed", json!({ "id": "c1" })));
    assert_not_found(p.await);
    assert_eq!([gone, closing].map(|api| api.listener_count()), [0, 0]);
}

/// a project-wide or unfiltered attention wait just stops watching a closed session
#[rt::test(paused)]
async fn an_unfiltered_attention_wait_stops_watching_a_closed_session() {
    time::mock_now(0);
    let api = listing([chat_summary(), chat(named("c2"))]);
    let p = wait_attention(&api, WatchScope::all(), &stamp(5), 5_000.0);
    immediate().await;
    api.emit(&bus_event("session.closed", json!({ "id": "c1" })));
    api.on(DaemonMethod::Get, SESSIONS, list([chat_summary(), done_at("c2", 9)]));
    activity_event(&api, "c2", &finished(9));
    let r = elapse(p, 300).await.unwrap();
    assert_eq!((ids(&r), r.cursor.clone()), (vec!["c2"], stamp(9)));
}

/// a single-session attention wait is scoped by its sessionId alone, so no selection can disagree with it
#[rt::test(paused)]
async fn a_single_session_attention_wait_is_scoped_by_its_id_alone() {
    time::mock_now(0);
    let flagged = |id: &'static str, n| {
        chat(|s| {
            s.id = id.into();
            s.activity = Some(finished(n));
        })
    };
    let api = listing([flagged("c1", 7), flagged("c2", 9)]);
    let r = elapse(wait_attention(&api, WatchScope::Session("c1".into()), &stamp(5), 5_000.0), 300).await.unwrap();
    assert_eq!((ids(&r), r.cursor.clone()), (vec!["c1"], stamp(7)), "c2 qualifies too, and is not watched");
}

fn goal(status: AgentGoalStatus, continuing: bool) -> Option<Option<AgentChatGoalSummary>> {
    Some(Some(AgentChatGoalSummary { objective: "Make the build green".into(), status, continuing }))
}

/// waitForTurn: while the host reports a goal continuing, a new settled turn is a pause between two goal turns — the wait goes on until
/// the goal stops
#[rt::test(paused)]
async fn wait_for_turn_goes_on_while_a_goal_continues() {
    time::mock_now(0);
    let active = || goal(AgentGoalStatus::Active, true);
    let idle = chat_summary();
    let api = listing([idle.clone()]);
    let p = wait_turn(&api, turn_baseline(&idle), 5_000.0);
    immediate().await;
    updated(&api, &running(|s| s.goal = active()));
    // A host poll between two goal turns: t2 settled, and Codex starts t3 by itself.
    updated(&api, &done(|s| s.goal = active()));
    let third = |mut s: SessionSummary, state, completed, goal| {
        s.latest_turn = latest(Some("t3"), state, Some(4), completed);
        s.goal = goal;
        s
    };
    updated(&api, &third(running(same), TurnState::Running, None, active()));
    updated(&api, &third(done(same), TurnState::Completed, Some(5), active()));
    immediate().await;
    assert!(!p.is_settled(), "no outcome while the goal continues");
    updated(&api, &third(done(same), TurnState::Completed, Some(5), goal(AgentGoalStatus::Paused, false)));
    let r = p.await.unwrap();
    assert_eq!(r.outcome, TurnOutcome::Completed);
    let summary = r.summary.unwrap();
    let turn_id = summary.latest_turn.clone().flatten().unwrap().turn_id;
    assert_eq!(
        (turn_id.as_deref(), summary.goal.clone().flatten().unwrap().status),
        (Some("t3"), AgentGoalStatus::Paused),
        "the summary is the one where the goal stopped"
    );
    // What needs the caller still ends the wait at once, goal or not.
    let asked = listing([done(|s| {
        s.has_pending_user_input = Some(true);
        s.goal = active();
    })]);
    assert_eq!(wait_turn(&asked, turn_baseline(&idle), 5_000.0).await.unwrap().outcome, TurnOutcome::NeedsInput);
}

/// waitForTurn: an errored session whose goal the host still reports continuing (a restart's owed resume) is not failed until the goal
/// stops continuing
#[rt::test(paused)]
async fn wait_for_turn_an_errored_session_with_a_continuing_goal_is_not_failed_yet() {
    time::mock_now(0);
    let errored = |continuing| {
        chat(|s| {
            s.chat_session_status = Some(ThreadSessionStatus::Error);
            s.goal = goal(AgentGoalStatus::Active, continuing);
        })
    };
    let api = listing([errored(true)]);
    let p = wait_turn(&api, turn_baseline(&chat_summary()), 5_000.0);
    immediate().await;
    assert!(!p.is_settled(), "the ladder holds its error rung back, and so does the wait");
    // The resume failed: the host clears its mark, the goal is still active in the provider's store, and it no longer continues.
    updated(&api, &errored(false));
    let r = p.await.unwrap();
    assert_eq!(r.outcome, TurnOutcome::Failed);
    assert!(!r.summary.unwrap().goal.clone().flatten().unwrap().continuing);
}

/// waitWhileWorking re-reads each chat's HEAD on every bus event, never its whole snapshot
#[rt::test(paused)]
async fn wait_while_working_re_reads_each_chats_head_on_every_bus_event() {
    time::mock_now(0);
    // The summary says idle (so the thread is what decides); the thread works for three reads, then replies.
    let t2 = |state, completed_at| Turn { turn_id: Some("t2".into()), state, completed_at, ..turn() };
    let working = ThreadSnapshotPayload {
        head: ThreadHead {
            session: ThreadSessionState { active_turn_id: Some("t2".into()), ..ThreadSessionState::new(ThreadSessionStatus::Running) },
            ..head()
        },
        turns: vec![turn(), t2(TurnState::Running, None)],
        ..snapshot()
    };
    let finished = ThreadSnapshotPayload {
        turns: vec![turn(), t2(TurnState::Completed, Some(stamp(3)))],
        items: vec![ThreadMessageItem { turn_id: Some("t2".into()), ..message(ThreadMessageRole::Assistant, "All done.") }.into()],
        ..snapshot()
    };
    let api = listing([chat_summary()]);
    let bus: Weak<FakeDaemonApi> = Rc::downgrade(&api);
    let reads = RefCell::new(0);
    api.on_fn(DaemonMethod::Get, "/api/sessions/c1/thread", move |_| {
        *reads.borrow_mut() += 1;
        let busy = *reads.borrow() <= 3;
        // Each "still working" read is followed by a bus event about the chat: the loop's only wake-up.
        if busy {
            let bus = bus.clone();
            rt::spawn(async move {
                immediate().await;
                updated(&bus.upgrade().unwrap(), &chat_summary());
            })
            .detach();
        }
        Ok(DaemonResponse { status: 200, body: json!({ "kind": "snapshot", "thread": if busy { &working } else { &finished } }) })
    });
    let opts = WaitWhileWorkingOptions::new(30_000.0, AbortSignal::never(), now());
    let result = wait_while_working(&*api, &["c1".to_owned()], opts).await.unwrap();
    assert!(!result.timed_out);
    assert_eq!(time::now_ms(), 0, "woken by the bus, not by the safety re-check");
    let report = result.reports["c1"].as_ref().unwrap();
    assert_eq!(report.state, WorkState::Idle);
    assert_eq!(report.reply.as_deref(), Some("All done."));
    assert_eq!(report.last_turn, Some(WorkReportTurn { turn: 2, turn_id: "t2".into(), state: TurnState::Completed }));
    let calls = api.calls.borrow();
    let mut thread_calls = calls.iter().filter(|call| call.path.starts_with("/api/sessions/c1/"));
    let head_only = |call: &orq_mcp_3::mcp::testing::Call| call.path == "/api/sessions/c1/head" && call.query.as_ref().unwrap()["replyChars"] == "40000";
    assert!(thread_calls.all(head_only), "the head only, never /thread");
}
