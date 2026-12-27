//! Port of apps/daemon/src/agent-host/orchestration/turn-watchdog.ts
//!
//! Agent host: the turn liveness watchdog (spec §3.1 "Turn liveness watchdogs pause on the user").
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/GrokAdapter.ts` `:94-101` (the two windows and why), `:507-510`
//! (`hasLivenessPause`), `:729-777` (`settleStalledTurn` re-checks the pause immediately before cancelling) and `:778-812` (the watchdog
//! sleeps on the remaining window and wakes on activity).
//!
//! Differs from T3 in one way that matters: T3 runs it inside the Grok adapter, so only Grok gets it. Here it is host-side, fed from the same
//! runtime event stream ingestion reads, so every adapter is covered and no adapter can forget it (§4.1 "enforced by the orchestration
//! layer").
//!
//! Three rules, all load-bearing:
//! - **10 minutes** with no activity, **30 minutes** while a tool call is open, and **an hour** while the thread's goal is active (goals
//!   §5.2), the longer window always winning;
//! - the deadline does not start until the protocol has produced observable progress;
//! - it is **paused entirely** while an approval or user-input request is pending: a turn waiting on a human is not a stalled turn, and a
//!   watchdog that ignored that would cancel every request the user left open over lunch. Its own pause knows only this turn's cards; a card
//!   an EARLIER turn raised and the user still holds (one whose asker outlived that turn: a subagent's own question, a waiting wake's: they
//!   ride no turn) is asked of the host (`waiting_on_user`) when the window runs out, and while one is held the watchdog looks again a window
//!   later instead of cancelling.
use super::runtime_seams::Clock;
use indexmap::IndexSet;
use orq_agent_host_support_2::agent_host::support::deadline::TURN_LIVENESS_WINDOWS;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, RuntimeEventBody, is_tool_lifecycle_item_type};
use rt::num::round_i64;
use rt::time::{Timer, set_timeout};
use std::cell::RefCell;
use std::rc::Rc;

/// The turn [`TurnWatchdogOptions::on_stalled`] is told of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StalledTurn {
    pub thread_id: String,
    pub turn_id: String,
    pub elapsed_ms: i64,
    /// The limit that applied.
    pub window_ms: i64,
}

/// What [`create_turn_watchdog`] runs on. The callbacks are called with no borrow of the watchdog's state held.
#[derive(Clone)]
pub struct TurnWatchdogOptions {
    pub thread_id: String,
    pub clock: Rc<dyn Clock>,
    /// Whether the thread's goal is active right now (goals §5.2). While it is, the window is `max(goal_ms, the normal window)`: a goal run's
    /// verifier rounds can go quiet for longer than a turn's idle window, and cancelling one would end the goal the user left running. No
    /// single timer sleeps past the normal window, and each wake re-reads this, so the answer is honoured in both directions: a goal that
    /// became active after the timer was armed keeps the turn alive, and one that ended is not granted the hour.
    ///
    /// Asked inside [`TurnWatchdog::observe`] too: the caller must not hold a mutable borrow of what this reads.
    pub is_goal_active: Option<Rc<dyn Fn() -> bool>>,
    /// Cancel the provider turn and settle it as failed with this message.
    pub on_stalled: Rc<dyn Fn(StalledTurn)>,
    /// Whether the thread holds a card waiting on the user right now: any card, not only this turn's (the host reads its fold). Asked when the
    /// window runs out: a turn is never stalled while the user holds a card, so the watchdog looks again a window later, and a card closed
    /// since (answered, or settled by the host itself) leaves the turn watched as before.
    pub waiting_on_user: Option<Rc<dyn Fn() -> bool>>,
}

#[derive(Default)]
struct WatchdogState {
    turn_id: Option<String>,
    observed_progress: bool,
    last_activity_at: i64,
    handle: Option<Timer>,
    open_tools: IndexSet<String>,
    open_requests: IndexSet<String>,
}

/// One thread's watchdog. An armed timer keeps it alive, as its closure does in TS: [`TurnWatchdog::stop`] it before dropping it.
pub struct TurnWatchdog {
    options: TurnWatchdogOptions,
    state: RefCell<WatchdogState>,
}

/// A watchdog that has seen no turn yet.
pub fn create_turn_watchdog(options: TurnWatchdogOptions) -> Rc<TurnWatchdog> {
    Rc::new(TurnWatchdog { options, state: RefCell::default() })
}

impl TurnWatchdog {
    /// Feed every runtime event for this thread, in order.
    pub fn observe(self: &Rc<Self>, event: &RuntimeEvent) {
        match &event.body {
            RuntimeEventBody::TurnStarted(_) => {
                let now = self.now();
                {
                    let mut state = self.state.borrow_mut();
                    if event.turn_id.is_some() {
                        state.turn_id.clone_from(&event.turn_id);
                    }
                    state.observed_progress = false;
                    state.open_tools.clear();
                    state.last_activity_at = now;
                }
                // The deadline does not start until the protocol produces observable progress, so `turn.started` alone does not arm it.
                self.disarm();
            }
            RuntimeEventBody::TurnCompleted(_) | RuntimeEventBody::TurnAborted(_) | RuntimeEventBody::SessionExited(_) => self.stop(),
            RuntimeEventBody::ItemStarted(payload) => {
                if let Some(item_id) = present(&event.item_id)
                    && is_tool_lifecycle_item_type(payload.item_type.as_str())
                {
                    self.state.borrow_mut().open_tools.insert(item_id.to_owned());
                }
                self.touch();
            }
            RuntimeEventBody::ItemCompleted(_) => {
                if let Some(item_id) = present(&event.item_id) {
                    self.state.borrow_mut().open_tools.swap_remove(item_id);
                }
                self.touch();
            }
            RuntimeEventBody::RequestOpened(_) | RuntimeEventBody::UserInputRequested(_) => {
                if let Some(request_id) = present(&event.request_id) {
                    self.state.borrow_mut().open_requests.insert(request_id.to_owned());
                }
                // Paused: a turn waiting on a human is not a stalled turn.
                self.disarm();
                let now = self.now();
                let mut state = self.state.borrow_mut();
                state.last_activity_at = now;
                state.observed_progress = true;
            }
            RuntimeEventBody::RequestResolved(_) | RuntimeEventBody::UserInputResolved(_) => {
                if let Some(request_id) = present(&event.request_id) {
                    self.state.borrow_mut().open_requests.swap_remove(request_id);
                }
                self.touch();
            }
            _ => self.touch(),
        }
    }

    /// Forget the turn and its timer; a later event starts it over.
    pub fn stop(&self) {
        {
            let mut state = self.state.borrow_mut();
            state.turn_id = None;
            state.observed_progress = false;
            state.open_tools.clear();
            state.open_requests.clear();
        }
        self.disarm();
    }

    fn now(&self) -> i64 {
        self.options.clock.now().ms().unwrap_or(0)
    }

    fn paused(&self) -> bool {
        !self.state.borrow().open_requests.is_empty()
    }

    fn normal_window_ms(&self) -> i64 {
        if self.state.borrow().open_tools.is_empty() { TURN_LIVENESS_WINDOWS.idle_ms } else { TURN_LIVENESS_WINDOWS.active_tool_ms }
    }

    fn window_ms(&self) -> i64 {
        let normal = self.normal_window_ms();
        // Never shorter than the normal window: a goal only ever buys time.
        if self.options.is_goal_active.as_ref().is_some_and(|active| active()) { TURN_LIVENESS_WINDOWS.goal_ms.max(normal) } else { normal }
    }

    fn disarm(&self) {
        let handle = self.state.borrow_mut().handle.take();
        if let Some(handle) = handle {
            handle.clear();
        }
    }

    fn arm(self: &Rc<Self>) {
        self.disarm();
        let watching = {
            let state = self.state.borrow();
            state.turn_id.is_some() && state.observed_progress
        };
        if !watching || self.paused() {
            return;
        }
        let elapsed = self.now() - self.state.borrow().last_activity_at;
        // Never sleep past the NORMAL window on the goal's word (goals §5.2): the goal row lands after the event that armed this timer (the
        // watchdog observes an event before ingestion folds it), so a goal that just ended still reads active here. Every wake re-reads the
        // window; a goal that is still active simply re-arms.
        self.wake_after((self.window_ms() - elapsed).max(0).min(self.normal_window_ms()));
    }

    fn wake_after(self: &Rc<Self>, ms: i64) {
        let me = self.clone();
        let handle = set_timeout(ms, move || me.expire()).unref();
        self.state.borrow_mut().handle = Some(handle);
    }

    fn expire(self: &Rc<Self>) {
        self.state.borrow_mut().handle = None;
        // Re-check the pause immediately before cancelling: a request may have opened while the timer was sleeping.
        let turn_id = self.state.borrow().turn_id.clone();
        let Some(turn_id) = turn_id.filter(|_| !self.paused()) else {
            self.arm();
            return;
        };
        let since_activity = self.now() - self.state.borrow().last_activity_at;
        // The window that expired, read before the open tools are forgotten, so the message names the limit that actually applied.
        let expired = self.window_ms();
        if since_activity < expired {
            self.arm();
            return;
        }
        if self.options.waiting_on_user.as_ref().is_some_and(|waiting| waiting()) {
            // A card the user still holds (an earlier turn's, which this turn's own pause no longer knows) is never a stall: look again a
            // normal window later (no timer sleeps past one on the goal's word).
            self.wake_after(self.normal_window_ms());
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            state.turn_id = None;
            state.observed_progress = false;
            state.open_tools.clear();
        }
        (self.options.on_stalled)(StalledTurn {
            thread_id: self.options.thread_id.clone(),
            turn_id,
            elapsed_ms: since_activity,
            window_ms: expired,
        });
    }

    fn touch(self: &Rc<Self>) {
        let now = self.now();
        {
            let mut state = self.state.borrow_mut();
            state.last_activity_at = now;
            state.observed_progress = true;
        }
        self.arm();
    }
}

/// The message a stalled turn is settled with (§3.1).
pub fn stalled_turn_message(elapsed_ms: i64, window_ms: i64) -> String {
    let minutes = round_i64(window_ms as f64 / 60_000.0).max(1);
    let elapsed_minutes = round_i64(elapsed_ms as f64 / 60_000.0).max(1);
    format!("The agent produced no activity for {elapsed_minutes} minutes (the limit is {minutes}). The turn was cancelled.")
}

/// JS truthiness of an optional id: an empty one counts as absent.
fn present(id: &Option<String>) -> Option<&str> {
    id.as_deref().filter(|id| !id.is_empty())
}

#[cfg(test)]
#[path = "turn_watchdog_test.rs"]
mod turn_watchdog_test;
