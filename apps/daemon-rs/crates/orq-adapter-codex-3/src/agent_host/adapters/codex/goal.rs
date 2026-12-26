//! Port of apps/daemon/src/agent-host/adapters/codex/goal.ts
//!
//! Codex adapter: the provider's goal (goals §3.2, §6, §6.2: `docs/superpowers/specs/2026-09-24-agent-goals-design.md`).
//!
//! Codex owns its goal outright: `thread/goal/*` reads and writes it, the app-server starts the continuation turns itself, and
//! `thread/goal/updated` / `thread/goal/cleared` report every move: after each set, on the model's `create_goal` / `update_goal`,
//! on progress flushes and at turn stop, and once as a snapshot after every `thread/resume`. This module mirrors it:
//!
//! - [`agent_goal_from_codex`] normalises a `ThreadGoal` field-wise;
//! - [`CodexGoalTracker`] keeps, per session, the goal as the provider last described it and the goal the thread was last told,
//!   names every change (goals §6.2.1), throttles `progress` (goals §6), weighs the resume snapshot against the fold's goal and
//!   decides a carry (goals §6.2.2), and discards a response a later notification overtook (goals §6.2.5);
//! - [`codex_goal_status_summary`] is the host `/goal` status text (goals §6.2.3).
//!
//! Pure over its own state and an injected clock, like the normaliser, so a test drives it without a child.
use super::generated::protocol::v2::ThreadGoalStatus;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentGoal, GoalUpdatedPayload};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// ONE deadline for a whole `/goal` command (goals §6.2.3): its settle wait and every request it makes share it, so a replace
/// (`get`, `clear`, `set`) against a wedged goal store is refused at 10 s, not 30. The same bound as
/// `AGENT_HOST_DEADLINES.submit_ms`. A carry is bounded by it too.
pub const CODEX_GOAL_COMMAND_MS: i64 = 10_000;

/// How long a `/goal` command waits, inside its own deadline, for this home's goal to settle (a resume snapshot still on its way,
/// a carry still landing) before it runs anyway. Both normally take milliseconds.
pub const CODEX_GOAL_SETTLE_MS: i64 = 2_000;

/// The `/goal` answer when there is no goal (goals §6.2.3): `status`, `clear`, `pause` and `resume` alike, never an error row
/// quoting the provider.
pub const NO_GOAL_SUMMARY: &str = "No goal is set.";

/// The `/goal resume` answer for a goal that reached its token budget. Codex would keep it `budgetLimited` without a word: a set
/// to `active` at or over the budget lands `budgetLimited` again (fixtures README observation 23). So nothing is sent.
pub const GOAL_BUDGET_REACHED_SUMMARY: &str =
    "This goal reached its token budget and can't be resumed. Set a new goal or clear it.";

/// The `/goal pause` answer for a goal that already stopped at its budget: Codex keeps a budget-limited goal budget-limited, and
/// the unchanged update is no row, so the command would otherwise say nothing at all.
pub const GOAL_AT_BUDGET_SUMMARY: &str = "This goal already stopped at its token budget.";

/// The `/goal edit` answer when there is no goal to edit. A bare `set {objective}` would CREATE an active goal instead (fix round
/// 1, ruling 1).
pub const NO_GOAL_TO_EDIT_SUMMARY: &str = "No goal is set. Use /goal <objective> to set one.";

/// A `ThreadGoal` off the wire as an [`AgentGoal`], or `None` when it has no usable objective or status. `timeUsedSeconds` becomes
/// `elapsed_ms` and the unix-seconds `createdAt` becomes the ISO `set_at`; `threadId` and `updatedAt` are dropped. Field-wise: a
/// malformed counter is left out rather than failing the goal.
pub fn agent_goal_from_codex(value: &Value) -> Option<AgentGoal> {
    let _ = value;
    todo!()
}

/// What a [`CodexGoalTracker`] starts from.
#[derive(Clone, Default)]
pub struct CodexGoalTrackerOptions {
    /// The goal the host's fold holds (goals §4.6 `knownGoal`): what the thread already shows, so only a real change becomes a row.
    /// `None` is no goal.
    pub known: Option<AgentGoal>,
    /// This session replaces one for an account switch (goals §4.6 `carryGoal`): an unfinished goal the new account's home does not
    /// know is re-created rather than reported cleared (goals §6.2.2).
    pub carry: bool,
    /// Milliseconds, for the throttle; `rt::time::now_ms` by default.
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// One session's view of its thread's goal (goals §6). Shared as `Rc` between the session and its normaliser: `&self` methods over
/// cells.
///
/// Two goals are kept apart on purpose: the provider's latest word, which the next change is named against and a `cleared` row's
/// `previous` quotes, and the goal the thread was last TOLD, which decides whether a counters-only update is news. A `progress`
/// update the throttle holds back still moves the first, so a repeat of it after the window reaches the thread.
pub struct CodexGoalTracker {
    goal: RefCell<Option<AgentGoal>>,
    notifications: Cell<i64>,
    snapshot_pending: Cell<bool>,
    carry_request: RefCell<Option<AgentGoal>>,
    /// A carry is in flight: the goal it re-creates is `restored`, never `set`.
    carrying: Cell<bool>,
}

impl CodexGoalTracker {
    /// `new CodexGoalTracker(options)`.
    pub fn new(options: CodexGoalTrackerOptions) -> Self {
        let _ = options;
        todo!()
    }

    /// The goal as the provider last described it; before anything did, the fold's.
    pub fn current(&self) -> Option<AgentGoal> {
        self.goal.borrow().clone()
    }

    /// How many goal notifications this session has observed. A request captures it when sent; its response is stale once it moved
    /// (goals §6.2.5).
    pub fn notification_count(&self) -> i64 {
        self.notifications.get()
    }

    /// A reply to a request sent at `sent_at` is stale when a notification was observed since (goals §6.2.5), or when the resume
    /// snapshot has not been read yet: until it has, a reply describes a home the snapshot has not been weighed against, and on an
    /// account switch a `get` answered before it would clear the very goal the carry is about to re-create.
    pub fn is_stale(&self, sent_at: i64) -> bool {
        self.snapshot_pending.get() || sent_at != self.notifications.get()
    }

    /// Nothing is pending: no resume snapshot is expected and no carry is requested or in flight. A `/goal` command waits for this
    /// (bounded), so it never acts on a home whose goal is still being settled.
    pub fn settled(&self) -> bool {
        !self.snapshot_pending.get() && self.carry_request.borrow().is_none() && !self.carrying.get()
    }

    /// The next goal notification is the snapshot `thread/resume` sends: an `updated` when the thread has a goal, a `cleared` when
    /// it has none (fixture 07). Set BEFORE the request: the snapshot can be read off the wire before the resume's own reply is.
    pub fn expect_resume_snapshot(&self) {
        self.snapshot_pending.set(true);
    }

    /// No snapshot is coming after all: the resume failed, or a turn started (the server sends the snapshot before its idle
    /// continuation can begin).
    pub fn cancel_resume_snapshot(&self) {
        self.snapshot_pending.set(false);
    }

    /// A `thread/goal/updated` (the mapped goal) or `thread/goal/cleared` (`None`): the row to emit, if any.
    pub fn notified(&self, next: Option<AgentGoal>) -> Option<GoalUpdatedPayload> {
        let _ = next;
        todo!()
    }

    /// A goal notification this build could not read (a status it does not know). The provider still spoke: an earlier reply is
    /// stale, and a snapshot it was is over. The goal itself stays as it was; the normaliser surfaces the frame.
    pub fn unreadable(&self) {
        self.notifications.set(self.notifications.get() + 1);
        self.snapshot_pending.set(false);
    }

    /// The goal a response to one of our requests carries. Discarded when it [`Self::is_stale`]: a notification observed since is
    /// at least as new, and re-emitting the response would put an older state back (goals §6.2.5).
    pub fn responded(&self, next: Option<AgentGoal>, sent_at: i64) -> Option<GoalUpdatedPayload> {
        let _ = (next, sent_at);
        todo!()
    }

    /// `thread/start` opened a new thread, which has no goal of its own.
    pub fn fresh_thread(&self) -> Option<GoalUpdatedPayload> {
        todo!()
    }

    /// The goal the session must re-create for an account switch, once.
    pub fn take_carry(&self) -> Option<AgentGoal> {
        self.carry_request.borrow_mut().take()
    }

    /// The re-create failed: the provider has no goal, so the fold's is cleared.
    pub fn carry_failed(&self) -> Option<GoalUpdatedPayload> {
        todo!()
    }
}

/// The `thread/goal/set` of [`codex_goal_carry`], its fields as `ThreadGoalSetParams` spells them.
#[derive(Clone, Debug, PartialEq)]
pub struct CodexGoalCarry {
    pub objective: String,
    /// `Active` or `Paused`.
    pub status: ThreadGoalStatus,
    /// `None` leaves the key out; `Some(None)` is an explicit `null`.
    pub token_budget: Option<Option<i64>>,
}

/// The `thread/goal/set` that re-creates the fold's goal on a new account's home (goals §6.2.2): active only when it was active,
/// paused otherwise (a blocked or limited goal must not start running on its own), with the budget it had. An unknown budget is
/// left to the provider's default.
pub fn codex_goal_carry(goal: &AgentGoal) -> CodexGoalCarry {
    let _ = goal;
    todo!()
}

/// `No goal is set.`, or `Goal <status>: <objective> — <tokens> tokens, <time>` with the budget beside the tokens when there is
/// one; a part the provider did not report is left out (goals §6.2.3). The objective is cut like a goal row's.
pub fn codex_goal_status_summary(goal: Option<&AgentGoal>) -> String {
    let _ = goal;
    todo!()
}
