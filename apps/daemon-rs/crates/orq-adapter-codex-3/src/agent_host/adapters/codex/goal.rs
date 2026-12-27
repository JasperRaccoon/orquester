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
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentGoal, AgentGoalChange, AgentGoalStatus, GOAL_SUMMARY_TEXT_CHARS, GoalUpdatedPayload, is_unfinished_goal, parse_agent_goal, same_goal_state,
};
use rt::date::Date;
use rt::{json, num, str16};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// At most one counters-only `progress` row per thread in this window (goals §6).
const CODEX_GOAL_PROGRESS_INTERVAL_MS: i64 = 30_000;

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

// --- Mapping (goals §6.2.1) ---

/// A Codex `ThreadGoalStatus` in the normalised spelling, or `None` for one this build does not know, which the caller surfaces.
fn agent_goal_status_from_codex(status: Option<&Value>) -> Option<AgentGoalStatus> {
    match ThreadGoalStatus::from(status?.as_str()?) {
        ThreadGoalStatus::Active => Some(AgentGoalStatus::Active),
        ThreadGoalStatus::Paused => Some(AgentGoalStatus::Paused),
        ThreadGoalStatus::Blocked => Some(AgentGoalStatus::Blocked),
        ThreadGoalStatus::UsageLimited => Some(AgentGoalStatus::UsageLimited),
        ThreadGoalStatus::BudgetLimited => Some(AgentGoalStatus::BudgetLimited),
        ThreadGoalStatus::Complete => Some(AgentGoalStatus::Complete),
        ThreadGoalStatus::Unrecognized(_) => None,
    }
}

/// A `ThreadGoal` off the wire as an [`AgentGoal`], or `None` when it has no usable objective or status. `timeUsedSeconds` becomes
/// `elapsed_ms` and the unix-seconds `createdAt` becomes the ISO `set_at`; `threadId` and `updatedAt` are dropped. Field-wise: a
/// malformed counter is left out rather than failing the goal.
pub fn agent_goal_from_codex(value: &Value) -> Option<AgentGoal> {
    let record = value.as_object()?;
    let status = agent_goal_status_from_codex(record.get("status"))?;
    let mut goal = Map::new();
    goal.insert("status".into(), status.as_str().into());
    for key in ["objective", "tokensUsed", "tokenBudget"] {
        if let Some(value) = record.get(key) {
            goal.insert(key.into(), value.clone());
        }
    }
    if let Some(seconds) = count(record.get("timeUsedSeconds")) {
        goal.insert("elapsedMs".into(), json::number(seconds * 1_000.0));
    }
    if let Some(set_at) = iso_from_unix_seconds(record.get("createdAt")) {
        goal.insert("setAt".into(), set_at.into());
    }
    parse_agent_goal(&Value::Object(goal))
}

fn count(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|value| value.is_finite() && *value >= 0.0)
}

fn iso_from_unix_seconds(value: Option<&Value>) -> Option<String> {
    let seconds = count(value).filter(|seconds| *seconds != 0.0)?;
    Date::new(seconds * 1_000.0).to_iso_string().ok()
}

// --- Naming a change (goals §6.2.1) ---

/// The change the goal `next` makes to `previous` (goals §6.2.1), before the throttle and the resume rules; a clear is the
/// tracker's, since it has no goal to name. The same goal in the same status is `Progress`: whether that is news is the tracker's
/// call too.
///
/// `Replaced` is an objective edited in place; a NEW goal row after a finished one (`create_goal` rewrites a complete goal with a
/// fresh creation time) is `Set`, as it is after a clear, and only one replacing an unfinished goal without a clear is `Replaced`
/// (the Claude and Grok rules, goals §6.1, §6.3). Any move to `active` is `Resumed`.
fn codex_goal_change(previous: Option<&AgentGoal>, next: &AgentGoal) -> AgentGoalChange {
    let Some(previous) = previous else { return AgentGoalChange::Set };
    if !same_goal_row(previous, next) {
        return if is_unfinished_goal(Some(previous)) { AgentGoalChange::Replaced } else { AgentGoalChange::Set };
    }
    if next.objective != previous.objective {
        return AgentGoalChange::Replaced;
    }
    if next.status == previous.status {
        return AgentGoalChange::Progress;
    }
    match next.status {
        AgentGoalStatus::Active => AgentGoalChange::Resumed,
        AgentGoalStatus::Paused => AgentGoalChange::Paused,
        AgentGoalStatus::Blocked => AgentGoalChange::Blocked,
        AgentGoalStatus::BudgetLimited | AgentGoalStatus::UsageLimited => AgentGoalChange::Limited,
        AgentGoalStatus::Complete => AgentGoalChange::Achieved,
        // Not a Codex status.
        AgentGoalStatus::Failed => AgentGoalChange::Failed,
    }
}

/// The same goal ROW: Codex keeps the creation time through an objective edit and a status change, and stamps a new one on a goal
/// it creates. A goal whose time is unknown is given the benefit of the doubt.
fn same_goal_row(a: &AgentGoal, b: &AgentGoal) -> bool {
    a.set_at.is_none() || b.set_at.is_none() || a.set_at == b.set_at
}

// --- The tracker (goals §6, §6.2) ---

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
    told: RefCell<Option<AgentGoal>>,
    last_row_at: Cell<Option<i64>>,
    notifications: Cell<i64>,
    snapshot_pending: Cell<bool>,
    carry_request: RefCell<Option<AgentGoal>>,
    /// A carry is in flight: the goal it re-creates is `restored`, never `set`.
    carrying: Cell<bool>,
    carry: bool,
    now: Rc<dyn Fn() -> i64>,
}

impl CodexGoalTracker {
    /// `new CodexGoalTracker(options)`.
    pub fn new(options: CodexGoalTrackerOptions) -> Self {
        // Field-wise, like everything else the tracker holds: an unusable goal is none.
        let known = options.known.and_then(|known| parse_agent_goal(&json::to_value(&known)));
        Self {
            goal: RefCell::new(known.clone()),
            told: RefCell::new(known),
            last_row_at: Cell::new(None),
            notifications: Cell::new(0),
            snapshot_pending: Cell::new(false),
            carry_request: RefCell::new(None),
            carrying: Cell::new(false),
            carry: options.carry,
            now: options.now.unwrap_or_else(|| Rc::new(rt::time::now_ms)),
        }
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
        self.notifications.set(self.notifications.get() + 1);
        if self.snapshot_pending.replace(false) {
            return self.snapshot(next);
        }
        self.observe(next)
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
        if self.is_stale(sent_at) {
            return None;
        }
        self.observe(next)
    }

    /// `thread/start` opened a new thread, which has no goal of its own.
    pub fn fresh_thread(&self) -> Option<GoalUpdatedPayload> {
        self.snapshot_pending.set(false);
        self.snapshot(None)
    }

    /// The goal the session must re-create for an account switch, once.
    pub fn take_carry(&self) -> Option<AgentGoal> {
        self.carry_request.borrow_mut().take()
    }

    /// The re-create failed: the provider has no goal, so the fold's is cleared.
    pub fn carry_failed(&self) -> Option<GoalUpdatedPayload> {
        self.carrying.set(false);
        self.observe(None)
    }

    /// Goals §6.2.2, against the fold's goal: the same state is no news (moved counters are `Progress`), a different one is
    /// `Restored`, none at all clears an unfinished goal, or, on an account switch, re-creates it.
    fn snapshot(&self, next: Option<AgentGoal>) -> Option<GoalUpdatedPayload> {
        let known = self.current();
        let Some(next) = next else {
            if !is_unfinished_goal(known.as_ref()) {
                // A finished goal the provider no longer keeps changes nothing anyone sees: the chip only ever shows an
                // unfinished goal.
                self.goal.replace(None);
                return None;
            }
            if self.carry {
                self.carry_request.replace(known);
                self.carrying.set(true);
                return None;
            }
            return self.observe(None);
        };
        self.goal.replace(Some(next.clone()));
        if same_goal_state(known.as_ref(), Some(&next)) {
            return self.progress(next);
        }
        Some(self.row(Some(next), AgentGoalChange::Restored, None))
    }

    fn observe(&self, next: Option<AgentGoal>) -> Option<GoalUpdatedPayload> {
        let previous = self.goal.replace(next.clone());
        if self.carrying.replace(false) && next.is_some() {
            return Some(self.row(next, AgentGoalChange::Restored, None));
        }
        let Some(next) = next else {
            // `Cleared` only when there was something to clear (goals §6.2.1).
            return previous.map(|previous| self.row(None, AgentGoalChange::Cleared, Some(previous)));
        };
        match codex_goal_change(previous.as_ref(), &next) {
            AgentGoalChange::Progress => self.progress(next),
            change => Some(self.row(Some(next), change, None)),
        }
    }

    /// Goals §6: a counters-only update is a row only when it is news and the window has passed.
    fn progress(&self, next: AgentGoal) -> Option<GoalUpdatedPayload> {
        // Every field, counters included.
        if self.told.borrow().as_ref() == Some(&next) {
            return None;
        }
        if self.last_row_at.get().is_some_and(|at| (self.now)() - at < CODEX_GOAL_PROGRESS_INTERVAL_MS) {
            return None;
        }
        Some(self.row(Some(next), AgentGoalChange::Progress, None))
    }

    fn row(&self, goal: Option<AgentGoal>, change: AgentGoalChange, previous: Option<AgentGoal>) -> GoalUpdatedPayload {
        self.told.replace(goal.clone());
        self.last_row_at.set(Some((self.now)()));
        GoalUpdatedPayload { goal, change, previous }
    }
}

// --- The carry (goals §6.2.2) ---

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
    CodexGoalCarry {
        objective: goal.objective.clone(),
        status: if goal.status == AgentGoalStatus::Active { ThreadGoalStatus::Active } else { ThreadGoalStatus::Paused },
        token_budget: goal.token_budget.map(|budget| budget.map(|budget| budget as i64)),
    }
}

// --- The `/goal` status text (goals §6.2.3) ---

/// `No goal is set.`, or `Goal <status>: <objective> — <tokens> tokens, <time>` with the budget beside the tokens when there is
/// one; a part the provider did not report is left out (goals §6.2.3). The objective is cut like a goal row's.
pub fn codex_goal_status_summary(goal: Option<&AgentGoal>) -> String {
    let Some(goal) = goal else { return NO_GOAL_SUMMARY.to_owned() };
    let mut parts = Vec::new();
    if let Some(used) = goal.tokens_used.map(group_digits) {
        parts.push(match goal.token_budget.flatten() {
            Some(budget) => format!("{used}/{} tokens", group_digits(budget)),
            None => format!("{used} tokens"),
        });
    }
    if let Some(elapsed_ms) = goal.elapsed_ms {
        parts.push(format_goal_elapsed(elapsed_ms));
    }
    let head = format!("Goal {}: {}", goal.status, clip(&goal.objective));
    if parts.is_empty() { head } else { format!("{head} — {}", parts.join(", ")) }
}

/// Codex's own compact duration (`format_goal_elapsed_seconds` in the TUI's `goal_display.rs`): `59s`, `30m`, `1h 30m`, `2h`,
/// `2d 23h 42m`.
fn format_goal_elapsed(ms: f64) -> String {
    let seconds = (ms / 1_000.0).floor().max(0.0) as i64;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let (hours, remaining_minutes) = (minutes / 60, minutes % 60);
    if hours >= 24 {
        return format!("{}d {}h {remaining_minutes}m", hours / 24, hours % 24);
    }
    if remaining_minutes == 0 { format!("{hours}h") } else { format!("{hours}h {remaining_minutes}m") }
}

/// `12345` → `12,345`.
fn group_digits(value: f64) -> String {
    rt::re!(r"\B(?=(\d{3})+(?!\d))", "g").replace(&num::to_string(num::round(value)), ",")
}

/// At most [`GOAL_SUMMARY_TEXT_CHARS`], the last an ellipsis, never splitting a surrogate pair: the same cut a goal row's summary
/// makes.
fn clip(text: &str) -> String {
    if str16::len(text) <= GOAL_SUMMARY_TEXT_CHARS {
        return text.to_owned();
    }
    let mut end = GOAL_SUMMARY_TEXT_CHARS - 1;
    if str16::char_code_at(text, end - 1).is_some_and(|last| (0xd800..=0xdbff).contains(&last)) {
        end -= 1;
    }
    format!("{}…", str16::trim_end(&str16::slice(text, 0, end as i64)))
}
