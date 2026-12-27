//! Port of apps/daemon/src/agent-host/orchestration/turn-watchdog.test.ts
use crate::kit::{EPOCH_ISO, runtime};
use orq_agent_host_2::agent_host::orchestration::testing::{TestClock, create_test_clock};
use orq_agent_host_orchestration_2::agent_host::orchestration::turn_watchdog::{StalledTurn, TurnWatchdog, TurnWatchdogOptions, create_turn_watchdog};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct Harness {
    clock: Rc<TestClock>,
    watchdog: Rc<TurnWatchdog>,
    stalled: Rc<RefCell<Vec<StalledTurn>>>,
    elapsed: Cell<i64>,
}

fn flag(value: &Rc<Cell<bool>>) -> Option<Rc<dyn Fn() -> bool>> {
    let value = value.clone();
    Some(Rc::new(move || value.get()))
}

fn harness(waiting_on_user: Option<Rc<dyn Fn() -> bool>>, is_goal_active: Option<Rc<dyn Fn() -> bool>>) -> Harness {
    let clock = create_test_clock(0);
    let stalled: Rc<RefCell<Vec<StalledTurn>>> = Rc::default();
    let sink = stalled.clone();
    let watchdog = create_turn_watchdog(TurnWatchdogOptions {
        thread_id: "t1".to_owned(),
        clock: clock.clone(),
        is_goal_active,
        on_stalled: Rc::new(move |turn| sink.borrow_mut().push(turn)),
        waiting_on_user,
    });
    Harness { clock, watchdog, stalled, elapsed: Cell::new(0) }
}

impl Harness {
    async fn at(&self, ms: i64) {
        self.clock.set(ms);
        rt::time::advance((ms - self.elapsed.replace(ms)) as u64).await;
    }
    fn observe(&self, r#type: &str, extra: Value) {
        self.watchdog.observe(&event(r#type, extra));
    }
    fn count(&self) -> usize {
        self.stalled.borrow().len()
    }
}

/// TS casts `payload: {}`; here each type gets the least its payload reads.
fn event(r#type: &str, extra: Value) -> RuntimeEvent {
    let payload = match r#type {
        "content.delta" => json!({ "streamKind": "assistant_text", "delta": "x" }),
        "turn.completed" => json!({ "state": "completed" }),
        "request.opened" => json!({ "requestType": "command_execution_approval", "dismissible": false }),
        "request.resolved" => json!({ "requestType": "command_execution_approval" }),
        _ => json!({}),
    };
    let mut event = json!({ "eventId": "e", "threadId": "t1", "createdAt": EPOCH_ISO, "type": r#type, "payload": payload });
    for (key, value) in extra.as_object().unwrap() {
        event[key] = value.clone();
    }
    runtime(event)
}

const MINUTE: i64 = 60_000;

/// "does not arm until the protocol produces observable progress"
#[rt::test(paused)]
async fn does_not_arm_until_observable_progress() {
    let h = harness(None, None);
    h.observe("turn.started", json!({ "turnId": "turn-1" }));

    h.at(10 * MINUTE * 2).await;
    assert_eq!(h.count(), 0);
}

/// "cancels a turn that goes silent for the idle window"
#[rt::test(paused)]
async fn cancels_a_turn_silent_for_the_idle_window() {
    let h = harness(None, None);
    h.observe("turn.started", json!({ "turnId": "turn-1" }));
    h.observe("content.delta", json!({ "turnId": "turn-1" }));
    h.at(10 * MINUTE).await;
    assert_eq!(h.count(), 1);
    assert_eq!(h.stalled.borrow()[0].turn_id, "turn-1");
}

/// "widens to the tool window while a tool call is open"
#[rt::test(paused)]
async fn widens_to_the_tool_window_while_a_tool_call_is_open() {
    let h = harness(None, None);
    h.observe("turn.started", json!({ "turnId": "turn-1" }));
    h.observe("item.started", json!({ "turnId": "turn-1", "itemId": "i1", "payload": { "itemType": "command_execution" } }));
    h.at(10 * MINUTE + 1_000).await;
    assert_eq!(h.count(), 0, "the idle window does not apply while a tool runs");
    h.at(30 * MINUTE).await;
    assert_eq!(h.count(), 1);
}

/// "is paused entirely while an approval is open"
#[rt::test(paused)]
async fn is_paused_entirely_while_an_approval_is_open() {
    let h = harness(None, None);
    h.observe("turn.started", json!({ "turnId": "turn-1" }));
    h.observe("content.delta", json!({ "turnId": "turn-1" }));
    h.observe("request.opened", json!({ "turnId": "turn-1", "requestId": "r1" }));

    h.at(30 * MINUTE * 3).await;
    assert_eq!(h.count(), 0, "a turn waiting on a human is not a stalled turn");

    h.observe("request.resolved", json!({ "turnId": "turn-1", "requestId": "r1" }));

    h.at(30 * MINUTE * 3 + 10 * MINUTE).await;
    assert_eq!(h.count(), 1, "the deadline restarts once the user answers");
}

/// "never stalls a turn while the thread holds a card waiting on the user — even one an earlier turn raised"
///
/// A question that outlives the turn that asked it (a subagent's own, a waiting wake's: they ride no turn) is gone from the per-turn pause
/// when that turn ends. A turn the provider starts later must not be cancelled for sitting quiet while the user still holds that card.
#[rt::test(paused)]
async fn never_stalls_while_the_thread_holds_a_card() {
    let waiting = Rc::new(Cell::new(true));
    let h = harness(flag(&waiting), None);
    h.observe("turn.started", json!({ "turnId": "turn-w" }));
    h.observe("content.delta", json!({ "turnId": "turn-w" }));

    h.at(10 * MINUTE).await;
    h.at(10 * MINUTE * 2).await;
    assert_eq!(h.count(), 0, "a card waiting on the user is never a stall");

    // The card closes and the turn stays quiet: the next look cancels it.
    waiting.set(false);
    h.at(10 * MINUTE * 3).await;
    assert_eq!(h.count(), 1);
    assert_eq!(h.stalled.borrow()[0].turn_id, "turn-w");
}

/// "stops on turn completion"
#[rt::test(paused)]
async fn stops_on_turn_completion() {
    let h = harness(None, None);
    h.observe("turn.started", json!({ "turnId": "turn-1" }));
    h.observe("content.delta", json!({ "turnId": "turn-1" }));
    h.observe("turn.completed", json!({ "turnId": "turn-1" }));
    h.at(30 * MINUTE * 2).await;
    assert_eq!(h.count(), 0);
}

/// "a card the user holds under an active goal: looked at again a normal window later, and the goal's window names the stall"
#[rt::test(paused)]
async fn a_card_held_under_an_active_goal() {
    let waiting = Rc::new(Cell::new(true));
    let h = harness(flag(&waiting), Some(Rc::new(|| true)));
    h.observe("turn.started", json!({ "turnId": "turn-g" }));
    h.observe("content.delta", json!({ "turnId": "turn-g" }));
    h.at(60 * MINUTE).await;
    assert_eq!(h.count(), 0, "a card waiting on the user is never a stall, goal or not");

    waiting.set(false);
    h.at(60 * MINUTE + 10 * MINUTE).await;
    assert_eq!(h.count(), 1);
    assert_eq!(h.stalled.borrow()[0].window_ms, 60 * MINUTE);
}

/// "while a goal is active a silent turn is not cancelled at the idle window"
#[rt::test(paused)]
async fn an_active_goal_outlasts_the_idle_window() {
    let h = harness(None, Some(Rc::new(|| true)));
    h.observe("turn.started", json!({ "turnId": "turn-1" }));
    h.observe("content.delta", json!({ "turnId": "turn-1" }));
    h.at(10 * MINUTE).await;
    assert_eq!(h.count(), 0, "10 silent minutes is one verifier round, not a stall");
    h.at(30 * MINUTE).await;
    assert_eq!(h.count(), 0);
    h.at(60 * MINUTE).await;
    assert_eq!(h.count(), 1, "an hour of silence still is");
    assert_eq!(h.stalled.borrow()[0].window_ms, 60 * MINUTE);
}

/// "a goal that turns active after the timer was armed is honoured when it fires"
///
/// The goal row usually lands AFTER the event that armed the timer: the watchdog observes a runtime event before ingestion folds it. The
/// window is re-read when the timer fires, so the idle deadline does not cancel it.
#[rt::test(paused)]
async fn a_goal_active_after_arming_is_honoured() {
    let active = Rc::new(Cell::new(false));
    let h = harness(None, flag(&active));
    h.observe("turn.started", json!({ "turnId": "turn-1" }));
    h.observe("content.delta", json!({ "turnId": "turn-1" }));
    active.set(true);
    h.at(10 * MINUTE).await;
    assert_eq!(h.count(), 0);
    h.at(60 * MINUTE).await;
    assert_eq!(h.count(), 1);
}

/// "a goal that ends while the timer is armed cancels at the normal window, not the hour"
///
/// The goal row lands AFTER the event that armed the timer, so the arming read a goal that was already over. No timer may outlive the normal
/// window on the goal's word.
#[rt::test(paused)]
async fn a_goal_ended_while_armed_cancels_at_the_normal_window() {
    let active = Rc::new(Cell::new(true));
    let h = harness(None, flag(&active));
    h.observe("turn.started", json!({ "turnId": "turn-1" }));
    h.observe("content.delta", json!({ "turnId": "turn-1" }));
    active.set(false);
    h.at(10 * MINUTE).await;
    assert_eq!(h.count(), 1);
    assert_eq!(h.stalled.borrow()[0].window_ms, 10 * MINUTE);
}
