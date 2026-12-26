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
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use rt::time::Timer;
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
#[allow(dead_code)]
struct WatchdogState {
    turn_id: Option<String>,
    observed_progress: bool,
    last_activity_at: i64,
    handle: Option<Timer>,
    open_tools: IndexSet<String>,
    open_requests: IndexSet<String>,
}

/// One thread's watchdog. An armed timer keeps it alive, as its closure does in TS: [`TurnWatchdog::stop`] it before dropping it.
#[allow(dead_code)]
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
        let _ = event;
        todo!()
    }

    /// Forget the turn and its timer; a later event starts it over.
    pub fn stop(&self) {
        todo!()
    }
}

/// The message a stalled turn is settled with (§3.1).
pub fn stalled_turn_message(elapsed_ms: i64, window_ms: i64) -> String {
    let _ = (elapsed_ms, window_ms);
    todo!()
}
