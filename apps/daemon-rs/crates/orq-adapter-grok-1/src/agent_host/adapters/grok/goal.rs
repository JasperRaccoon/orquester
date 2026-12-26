//! Port of apps/daemon/src/agent-host/adapters/grok/goal.ts
//!
//! Grok adapter: the provider's goal, mirrored (goals §3.3, §6.3).
//!
//! `/goal <objective>` is forwarded to the CLI, which runs the WHOLE goal inside one `session/prompt` turn (a planner, worker
//! rounds, one to three verifiers) and reports it on the private channel as `goal_updated`: the goal's entire state, on every
//! change and again whenever its counters move, sometimes twice byte for byte (fixtures README observations 53, 57). This module
//! turns that stream into `thread.goal.updated` payloads: one per real change, `progress` throttled (a phase move excepted),
//! replayed history held back and compared once, after the load.
//!
//! Every read of a frame is field-wise with a fallback: a malformed field is dropped, a malformed frame is a debug line, never an
//! error and never a `runtime.warning` (goals §7 item 3).
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentGoal, AgentGoalChange, AgentGoalStatus, GoalUpdatedPayload, is_unfinished_goal, parse_agent_goal, same_goal_state,
};
use rt::{json, num, str16};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::rc::Rc;

/// At most one `progress` update per thread in this window (goals §6).
const GROK_GOAL_PROGRESS_THROTTLE_MS: i64 = 30_000;

/// `last_check` for a `not_achieved` verdict (goals §6.3 item 2). On the `checked` row a NEW verdict produces it is the whole last
/// check, plus ` (attempt <n> of <max>)` when the frame names both counts, and never `last_event_detail`, which on a verdict frame is
/// still the worker's own summary of its round.
const GROK_GOAL_NOT_ACHIEVED_CHECK: &str = "Verification: not achieved";

/// Grok's goal status → the goal status set (goals §6.3 item 2). Observed: `active` and `complete`; the binary also names
/// `user_paused`, `back_off_paused`, `no_progress_paused`, `infra_paused`, `blocked` and `budget_limited`. `None` for anything else:
/// the caller keeps the status it already tracks rather than guess one.
fn grok_goal_status(status: Option<&Value>) -> Option<AgentGoalStatus> {
    match status?.as_str()? {
        "active" => Some(AgentGoalStatus::Active),
        "complete" => Some(AgentGoalStatus::Complete),
        "paused" | "interrupted" => Some(AgentGoalStatus::Paused),
        "blocked" => Some(AgentGoalStatus::Blocked),
        "budget_limited" => Some(AgentGoalStatus::BudgetLimited),
        "failed" => Some(AgentGoalStatus::Failed),
        // The four `*_paused` statuses the binary names, and any later one.
        other => other.ends_with("_paused").then_some(AgentGoalStatus::Paused),
    }
}

/// The change a `last_event` names when it is NEW (goals §6.3 item 3). `goal_cleared` is not here: it is a level, handled on its
/// own, and so is 1.0.34's clear, a frame whose `status` is `cleared`. Every other event (`planning_*`, `worker_*`,
/// `context_rotated`, anything later) is `progress` unless the status moved.
fn event_change(event: &str) -> Option<AgentGoalChange> {
    match event {
        "goal_created" => Some(AgentGoalChange::Set),
        "goal_paused" => Some(AgentGoalChange::Paused),
        "goal_resumed" => Some(AgentGoalChange::Resumed),
        "goal_completed" => Some(AgentGoalChange::Achieved),
        "budget_exceeded" => Some(AgentGoalChange::Limited),
        "premature_stop_detected" => Some(AgentGoalChange::Checked),
        _ => None,
    }
}

/// The change a status move names when no new event does. The spec's event list has none for `blocked` or `failed`, and a status
/// change is never a hidden `progress` row.
fn status_change(to: AgentGoalStatus) -> AgentGoalChange {
    match to {
        AgentGoalStatus::Active => AgentGoalChange::Resumed,
        AgentGoalStatus::Paused => AgentGoalChange::Paused,
        AgentGoalStatus::Blocked => AgentGoalChange::Blocked,
        AgentGoalStatus::BudgetLimited | AgentGoalStatus::UsageLimited => AgentGoalChange::Limited,
        AgentGoalStatus::Complete => AgentGoalChange::Achieved,
        AgentGoalStatus::Failed => AgentGoalChange::Failed,
    }
}

/// One `goal_updated` body, read field by field. `None` = missing or malformed.
struct GoalFrame {
    goal_id: Option<String>,
    objective: Option<String>,
    /// Verbatim, for the debug line an unknown status earns.
    status: Option<Value>,
    phase: Option<String>,
    /// The goal's planner is running (`planning: true`; absent, never `false`, once it is done).
    planning: bool,
    rounds: Option<f64>,
    event: Option<String>,
    event_at: Option<String>,
    detail: Option<String>,
    verdict: Option<String>,
    /// The verifier run's own report file: the identity of the run that gave the verdict.
    verdict_path: Option<String>,
    verdict_runs: Option<f64>,
    verdict_max_runs: Option<f64>,
    /// A verification is running: the verdict on the frame is the PREVIOUS one.
    verifying: bool,
    tokens_used: Option<f64>,
    token_budget: Option<Option<f64>>,
    elapsed_ms: Option<f64>,
}

/// A string with something in it, kept verbatim.
fn text(value: Option<&Value>) -> Option<String> {
    value?.as_str().filter(|value| !str16::trim(value).is_empty()).map(str::to_owned)
}

fn count(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
}

fn read_goal_frame(update: &Value) -> Option<GoalFrame> {
    let update = update.as_object()?;
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("goal_updated") {
        return None;
    }
    let is_true = |key: &str| update.get(key) == Some(&Value::Bool(true));
    Some(GoalFrame {
        goal_id: text(update.get("goal_id")),
        objective: text(update.get("objective")),
        status: update.get("status").cloned(),
        phase: text(update.get("phase")),
        planning: is_true("planning"),
        rounds: count(update.get("total_worker_rounds")),
        event: text(update.get("last_event")),
        event_at: text(update.get("last_event_timestamp")),
        detail: text(update.get("last_event_detail")),
        verdict: text(update.get("last_classifier_verdict")),
        verdict_path: text(update.get("last_classifier_details_path")),
        verdict_runs: count(update.get("classifier_runs_attempted")),
        verdict_max_runs: count(update.get("classifier_max_runs")),
        verifying: is_true("verifying_completion"),
        tokens_used: count(update.get("tokens_used")),
        token_budget: match update.get("token_budget") {
            Some(Value::Null) => Some(None),
            budget => count(budget).map(Some),
        },
        elapsed_ms: count(update.get("elapsed_ms")),
    })
}

/// The phase Grok's goal runs under while it works; the planner runs under it too.
const EXECUTING_PHASE: &str = "executing";
/// The phase a frame's `planning: true` names.
const GROK_GOAL_PLANNING_PHASE: &str = "planning";

/// The goal's phase as the thread shows it. Planning is not one of Grok's phases: its planner runs under `phase: "executing"` with a
/// `planning: true` flag, which is absent, never `false`, once the plan is written (observations 53, 57). The flag names the phase
/// `planning` wherever the goal runs, `executing` or no phase at all; on any other phase (a goal stopped, `idle`) the frame's own
/// phase stands, since a goal that is not running plans nothing.
fn phase_of(frame: &GoalFrame) -> Option<String> {
    if frame.planning && frame.phase.as_deref().is_none_or(|phase| phase == EXECUTING_PHASE) {
        Some(GROK_GOAL_PLANNING_PHASE.to_owned())
    } else {
        frame.phase.clone()
    }
}

/// `last_event_timestamp` carries nanoseconds; an ISO string holds milliseconds.
fn iso_of(value: Option<&str>) -> Option<String> {
    rt::date::parse_ms(value?).map(rt::date::iso)
}

/// One goal, or the goal a frame describes: Grok's `goal_id`, else the objective.
fn same_goal(a: &AgentGoal, b_goal_id: Option<&str>, b_objective: Option<&str>) -> bool {
    match (a.goal_id.as_deref(), b_goal_id) {
        (Some(a), Some(b)) => a == b,
        _ => Some(a.objective.as_str()) == b_objective,
    }
}

/// What a verifier's `not_achieved` says, with its attempt when both counts are known.
fn verification_check(frame: &GoalFrame) -> String {
    match (frame.verdict_runs, frame.verdict_max_runs) {
        (Some(runs), Some(max)) => format!("{GROK_GOAL_NOT_ACHIEVED_CHECK} (attempt {} of {})", num::to_string(runs), num::to_string(max)),
        _ => GROK_GOAL_NOT_ACHIEVED_CHECK.to_owned(),
    }
}

/// The goal a frame describes (goals §6.3 item 2), or `None` without a usable objective and status. `same` is the goal already
/// tracked when it IS this one: its status stands in for a status this adapter does not know, and it carries what the frames do not
/// repeat, the set time and a budget. `last_check` is decided by the caller, which knows whether a verification's verdict still
/// stands. Every field was read as `parse_agent_goal` would, so there is nothing left for it to drop.
fn goal_of(frame: &GoalFrame, same: Option<&AgentGoal>, last_check: Option<String>) -> Option<AgentGoal> {
    Some(AgentGoal {
        objective: frame.objective.clone().or_else(|| same.map(|goal| goal.objective.clone()))?,
        status: grok_goal_status(frame.status.as_ref()).or(same.map(|goal| goal.status))?,
        goal_id: frame.goal_id.clone(),
        phase: phase_of(frame),
        rounds: frame.rounds,
        last_check,
        tokens_used: frame.tokens_used,
        token_budget: frame.token_budget.or_else(|| same.and_then(|goal| goal.token_budget)),
        elapsed_ms: frame.elapsed_ms,
        // The frames carry no `created_at`; the creating event's time is it.
        set_at: (if frame.event.as_deref() == Some("goal_created") { iso_of(frame.event_at.as_deref()) } else { None })
            .or_else(|| same.and_then(|goal| goal.set_at.clone())),
    })
}

/// What a [`GrokGoalTracker`] starts from.
#[derive(Clone)]
pub struct GrokGoalTrackerOptions {
    /// The goal the thread shows (`StartSessionInput.knownGoal`); `None`: none.
    pub known_goal: Option<AgentGoal>,
    pub now: Rc<dyn Fn() -> i64>,
    /// A line for the debug log, with its detail.
    pub debug: Option<Rc<dyn Fn(&str, Option<&Value>)>>,
}

rt::string_enum! {
    /// How a session began.
    pub enum GrokSessionOpened { New = "new", Load = "load" }
}

/// One session's view of its goal (goals §6): the goal the thread SHOWS (seeded from `known_goal`, then every update emitted) and
/// the provider's own latest state, which a throttled `progress` or a replay can put ahead of it.
///
/// Every USABLE frame, live or replayed, moves the frame memory (the last event, the last verdict, the check that verdict made),
/// because that memory describes the provider's stream, not what was shown: after a load, the first live frame repeating the
/// replayed state is not news. A frame this tracker cannot use moves none of it. Only the byte-for-byte memory sees every frame.
///
/// No timers, deliberately. A throttled `progress` is not recorded as shown, so it goes out with the next frame that still differs
/// from what is shown, or, when the session ends first, as the next session's [`reconcile`](Self::reconcile).
pub struct GrokGoalTracker {
    options: GrokGoalTrackerOptions,
    state: RefCell<GoalState>,
}

/// What moves as frames arrive.
#[derive(Default)]
struct GoalState {
    /// The goal the thread shows.
    shown: Option<AgentGoal>,
    /// The provider's goal as its rows say: `Some(None)` once a row cleared it, `None` while no goal row has been seen in this
    /// session at all, which means "none" for a fresh session and nothing for a load.
    provider: Option<Option<AgentGoal>>,
    last_frame: Option<String>,
    last_event: Option<String>,
    last_verdict: Option<String>,
    /// The check a new `not_achieved` verdict made, while that verdict is still the latest word: the same event, the same verdict.
    /// Its text stays the `last_check` of the frames that repeat the verdict: they still carry the worker's summary in
    /// `last_event_detail`, and reading that would turn every repeat into a `progress` row undoing the check.
    check: Option<StandingCheck>,
    last_progress_at: Option<i64>,
    reconciled: bool,
}

/// A verification's `not_achieved`, standing until its event or verdict moves on.
#[derive(Clone)]
struct StandingCheck {
    event: Option<String>,
    verdict: String,
    text: String,
}

/// What one frame means, before deciding whether it is news.
struct Step {
    /// The provider's goal after the frame; `None` once it is cleared.
    goal: Option<AgentGoal>,
    change: AgentGoalChange,
    /// On `cleared`: the goal as it ended.
    previous: Option<AgentGoal>,
}

/// Which goal a frame's memory belongs to: Grok's `goal_id`, else the objective.
fn goal_key_of(frame: &GoalFrame) -> &str {
    frame.goal_id.as_deref().or(frame.objective.as_deref()).unwrap_or("")
}

/// The frame's `last_event`, as an event: the name AND its timestamp, because the name is sticky, repeated on every frame until the
/// next event.
fn event_key_of(frame: &GoalFrame) -> Option<String> {
    Some([goal_key_of(frame), frame.event.as_deref()?, frame.event_at.as_deref().unwrap_or("")].join("\0"))
}

/// The frame's verdict, as one verifier run's verdict. The run is named by its report file (`last_classifier_details_path`,
/// `…/goal-classifier-<id>-<n>.md`), never by `classifier_runs_attempted`, which moves when the NEXT run starts.
fn verdict_key_of(frame: &GoalFrame) -> Option<String> {
    Some([goal_key_of(frame), frame.verdict.as_deref()?, frame.verdict_path.as_deref().unwrap_or("")].join("\0"))
}

impl GrokGoalTracker {
    /// `new GrokGoalTracker(options)`. `known_goal` is parsed rather than trusted.
    pub fn new(options: GrokGoalTrackerOptions) -> Self {
        // Parsed rather than trusted: this goal can be re-emitted as a `cleared` row's `previous`, which must carry exactly the goal
        // fields (goals §4.1).
        let shown = options.known_goal.as_ref().and_then(|goal| parse_agent_goal(&json::to_value(goal)));
        Self { options, state: RefCell::new(GoalState { shown, ..Default::default() }) }
    }

    /// A LIVE `goal_updated` body: the update to emit, or `None` when it is no news.
    pub fn live(&self, update: &Value) -> Option<GoalUpdatedPayload> {
        let frame = self.read(update)?;
        let shown = self.state.borrow().shown.clone();
        let step = self.step(&frame, shown)?;
        self.state.borrow_mut().provider = Some(step.goal.clone());
        self.decide(step)
    }

    /// A REPLAYED body (`session/load`, goals §6.3 item 4): the past. It moves the provider's state and the frame memory and is
    /// never emitted.
    pub fn replayed(&self, update: &Value) {
        let Some(frame) = self.read(update) else { return };
        let provider = self.state.borrow().provider.clone().flatten();
        if let Some(step) = self.step(&frame, provider) {
            self.state.borrow_mut().provider = Some(step.goal);
        }
    }

    /// Once, when the session is up (goals §6.3 item 4): the provider's goal as its rows left it, against the goal the thread
    /// shows. `opened` decides what NO goal row means:
    /// - a FRESH session (`New`) has no goal by definition, so the provider's goal is none;
    /// - a LOAD (`Load`) speaks only on evidence: a replay without goal rows proves nothing, so that is no update; the provider's
    ///   next goal frame corrects the thread.
    ///
    /// Then, at most one update:
    /// - the provider has none, and the thread shows one unfinished: `cleared`;
    /// - the thread shows a goal running and the provider's last goal ENDED: the same goal is `achieved`/`failed`; another goal
    ///   means the one shown is gone, `cleared`, and nothing is said of the other;
    /// - a finished goal while the thread shows nothing running: nothing;
    /// - the same goal, objective and status, only its progress moved: `progress`;
    /// - anything else unfinished: `restored`;
    /// - nothing either side, or the same state: nothing.
    pub fn reconcile(&self, opened: GrokSessionOpened) -> Option<GoalUpdatedPayload> {
        let (provider, shown) = {
            let mut state = self.state.borrow_mut();
            if std::mem::replace(&mut state.reconciled, true) {
                return None;
            }
            if state.provider.is_none() && opened == GrokSessionOpened::Load {
                return None;
            }
            (state.provider.clone().flatten(), state.shown.clone())
        };
        let shows_running = is_unfinished_goal(shown.as_ref());
        let Some(provider) = provider else {
            return if shows_running { self.emit(None, AgentGoalChange::Cleared, shown) } else { None };
        };
        let is_same = shown.as_ref().is_some_and(|shown| same_goal(shown, provider.goal_id.as_deref(), Some(&provider.objective)));
        if !is_unfinished_goal(Some(&provider)) {
            if !shows_running {
                return None;
            }
            if !is_same {
                return self.emit(None, AgentGoalChange::Cleared, shown);
            }
            let change = if provider.status == AgentGoalStatus::Failed { AgentGoalChange::Failed } else { AgentGoalChange::Achieved };
            return self.emit(Some(provider), change, None);
        }
        if is_same && shown.as_ref().is_some_and(|shown| shown.objective == provider.objective && shown.status == provider.status) {
            if same_goal_state(shown.as_ref(), Some(&provider)) {
                return None;
            }
            let now = (self.options.now)();
            self.state.borrow_mut().last_progress_at = Some(now);
            return self.emit(Some(provider), AgentGoalChange::Progress, None);
        }
        self.emit(Some(provider), AgentGoalChange::Restored, None)
    }

    fn debug(&self, message: &str, detail: Option<Value>) {
        if let Some(debug) = &self.options.debug {
            debug(message, detail.as_ref());
        }
    }

    /// Read a body, dropping a byte-identical repeat (goals §6.3 item 1).
    fn read(&self, update: &Value) -> Option<GoalFrame> {
        let Some(frame) = read_goal_frame(update) else {
            self.debug("grok: goal_updated without an update object; dropped", None);
            return None;
        };
        let key = Some(json::stringify(update));
        let mut state = self.state.borrow_mut();
        if key == state.last_frame {
            return None;
        }
        state.last_frame = key;
        Some(frame)
    }

    /// What a frame means against `reference`: the goal the thread shows (live) or the provider's replayed state (replay). A frame
    /// that yields no usable goal changes no memory (see the struct's comment).
    fn step(&self, frame: &GoalFrame, reference: Option<AgentGoal>) -> Option<Step> {
        let event_key = event_key_of(frame);
        let verdict_key = verdict_key_of(frame);
        let (new_event, new_verdict, standing) = {
            let state = self.state.borrow();
            (event_key.is_some() && event_key != state.last_event, verdict_key != state.last_verdict, state.check.clone())
        };
        let not_achieved = frame.verdict.as_deref() == Some("not_achieved");
        // While `verifying_completion` is set the frame still carries the PREVIOUS verdict, the next verification is running, so it
        // is not read then (observation 57): reading it would make every new round a second check.
        let fresh_verdict = !frame.verifying && not_achieved && new_verdict;
        let same = reference.as_ref().filter(|goal| same_goal(goal, frame.goal_id.as_deref(), frame.objective.as_deref()));

        if frame.event.as_deref() == Some("goal_cleared") || frame.status.as_ref().and_then(Value::as_str) == Some("cleared") {
            // A level, not an edge: the provider has no goal until the next one is created, however often it repeats the frame.
            // 1.0.34 says it with the status alone: `/goal clear` answers `{goal_id: "", objective: "", status: "cleared",
            // phase: "idle"}` with NO `last_event` (fixture 30, observation 53). Its own fields are empty, so `previous` is the
            // goal as it was.
            let ended = goal_of(frame, same, frame.detail.clone()).or_else(|| reference.clone());
            self.remember(frame, event_key, verdict_key, None);
            return Some(Step { goal: None, change: AgentGoalChange::Cleared, previous: ended });
        }

        let check = match &verdict_key {
            Some(verdict) if fresh_verdict => Some(StandingCheck { event: event_key.clone(), verdict: verdict.clone(), text: verification_check(frame) }),
            _ => standing.filter(|check| check.event == event_key && Some(&check.verdict) == verdict_key.as_ref()),
        };
        // The ruling on check rows: the verdict's own text while it stands, the worker's `last_event_detail` otherwise (progress,
        // blocked, …).
        let last_check = check
            .as_ref()
            .map(|check| check.text.clone())
            .or_else(|| frame.detail.clone())
            .or_else(|| not_achieved.then(|| GROK_GOAL_NOT_ACHIEVED_CHECK.to_owned()));
        let goal = goal_of(frame, same, last_check);
        if grok_goal_status(frame.status.as_ref()).is_none() {
            let mut detail = Map::new();
            if let Some(status) = &frame.status {
                detail.insert("status".into(), status.clone());
            }
            detail.insert("kept".into(), json!(same.map(|goal| goal.status)));
            self.debug("grok: unknown goal status; keeping the tracked one", Some(Value::Object(detail)));
        }
        let Some(goal) = goal else {
            let detail = json!({ "goalId": frame.goal_id, "event": frame.event });
            self.debug("grok: goal_updated without a usable objective and status; dropped", Some(detail));
            return None;
        };
        self.remember(frame, event_key, verdict_key, check);

        let named = if new_event { frame.event.as_deref().and_then(event_change) } else { None };
        let change = if same.is_some_and(|same| goal.objective != same.objective) {
            // A new objective under the same `goal_id` is a new goal to the user, whatever event it rides (resumed, paused,
            // completed), and never a hidden, throttled `progress` row. Checked before the event is named.
            AgentGoalChange::Replaced
        } else if named == Some(AgentGoalChange::Set) {
            if same.is_none() && is_unfinished_goal(reference.as_ref()) { AgentGoalChange::Replaced } else { AgentGoalChange::Set }
        } else if let Some(named) = named {
            named
        } else {
            match same {
                // A goal the thread does not show, met mid-flight: its creation was before this session's first frame.
                None => AgentGoalChange::Restored,
                Some(_) if fresh_verdict => AgentGoalChange::Checked,
                Some(same) if goal.status != same.status => status_change(goal.status),
                Some(_) => AgentGoalChange::Progress,
            }
        };
        Some(Step { goal: Some(goal), change, previous: None })
    }

    /// Whether a live step is news, and the payload when it is.
    fn decide(&self, step: Step) -> Option<GoalUpdatedPayload> {
        let shown = self.state.borrow().shown.clone();
        if step.change == AgentGoalChange::Cleared {
            // Nothing shown, nothing to clear.
            shown?;
            return self.emit(None, AgentGoalChange::Cleared, step.previous);
        }
        if step.change == AgentGoalChange::Restored && !is_unfinished_goal(step.goal.as_ref()) {
            // A finished goal the thread never showed running is not news, the rule `reconcile` applies to a load. The CLI re-sends a
            // completed goal's frame, counters moved, during later turns of the session.
            return None;
        }
        if step.change == AgentGoalChange::Progress {
            if same_goal_state(shown.as_ref(), step.goal.as_ref()) {
                return None;
            }
            // Throttled, not coalesced, and no timer: the dropped update is not shown, so the next frame that still differs delivers
            // it once the window has passed, or the next session's `reconcile` does. A status or objective change is never
            // `progress`.
            //
            // A PHASE move is not throttled: the planner starting and ending is two moves per plan, and the chip names the phase.
            // Held back, the move could wait for good: 1.0.34 sends no goal frame while the parent works the goal after its plan
            // (fixture 30), so the chip read "planning" for the whole run.
            let now = (self.options.now)();
            let phase_moved = shown.is_some_and(|shown| shown.phase != step.goal.as_ref().and_then(|goal| goal.phase.clone()));
            let mut state = self.state.borrow_mut();
            if !phase_moved && state.last_progress_at.is_some_and(|last| now - last < GROK_GOAL_PROGRESS_THROTTLE_MS) {
                return None;
            }
            state.last_progress_at = Some(now);
        }
        // Every other change is an edge (a new event, a new verdict, a status, objective or goal that moved), so it cannot repeat, and
        // it is emitted even when the state it carries equals the one shown.
        self.emit(step.goal, step.change, None)
    }

    fn emit(&self, goal: Option<AgentGoal>, change: AgentGoalChange, previous: Option<AgentGoal>) -> Option<GoalUpdatedPayload> {
        self.state.borrow_mut().shown = goal.clone();
        Some(GoalUpdatedPayload { goal, change, previous })
    }

    /// Record a usable frame in the frame memory.
    fn remember(&self, frame: &GoalFrame, event_key: Option<String>, verdict_key: Option<String>, check: Option<StandingCheck>) {
        let mut state = self.state.borrow_mut();
        if event_key.is_some() {
            state.last_event = event_key;
        }
        if !frame.verifying && verdict_key.is_some() {
            state.last_verdict = verdict_key;
        }
        state.check = check;
    }
}

const REMINDER_CLOSE: &str = "</system-reminder>";
/// The sentence Grok's goal block continues with: what ends the objective.
const GOAL_BLOCK_NEXT: &str = "\n\nYou are working directly on this goal";

/// The `/goal <objective>` a replayed goal-set block stands for, or `None` for any other text (goals §6.3 item 5).
///
/// Grok replays the goal's user message as a ~6 KB `<system-reminder>` block (`A goal has been set: <objective>`, then the goal
/// workflow's standing instructions), never the `/goal …` the user typed. Only a message that LEADS with such a block, whose
/// first line sets the goal, is one. The objective runs to the block's own next sentence, so one with blank lines in it survives;
/// without that sentence, to whichever comes first, a blank line or the end of the block. Text after the block is the user's, and
/// stays beneath the `/goal` line.
pub fn goal_command_from_reminder(message: &str) -> Option<String> {
    let text = str16::trim_start(message);
    // The message LEADS with the block, and the block's first line sets the goal.
    let start = rt::re!(r"^<system-reminder>\s*A goal has been set:", "").exec(text)?;
    let rest = start.after();
    let (body, after) = rest.split_once(REMINDER_CLOSE).unwrap_or((rest, ""));
    let end = body.find(GOAL_BLOCK_NEXT).or_else(|| body.find("\n\n")).unwrap_or(body.len());
    let objective = str16::trim(&body[..end]);
    let command = if objective.is_empty() { "/goal".to_owned() } else { format!("/goal {objective}") };
    let after = str16::trim(after);
    Some(if after.is_empty() { command } else { format!("{command}\n\n{after}") })
}
