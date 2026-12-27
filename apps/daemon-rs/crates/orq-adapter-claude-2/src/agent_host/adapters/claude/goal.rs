//! Port of apps/daemon/src/agent-host/adapters/claude/goal.ts
//!
//! Claude adapter: the CLI's `/goal`, mirrored (goals §3.1, §6.1: `docs/superpowers/specs/2026-09-24-agent-goals-design.md`).
//!
//! `/goal <condition>` registers a session-scoped PROMPT Stop hook inside the CLI, evaluated by a small model at every turn end. The goal
//! is the CLI's; Orquester only mirrors it, from signals scattered over three channels:
//!
//! - the command's own output, a `<synthetic>` assistant frame carrying `local_command_run: {command: "goal"}`
//!   ([`parse_goal_command_output`]);
//! - a "not met" check, a synthetic main-thread `user` frame `Stop hook feedback:\n[<condition>]: <reason>`
//!   ([`match_goal_stop_hook_feedback`]), and the deferred evaluation's `Goal check-in: «…` ([`parse_goal_check_in`]);
//! - `active_goal`, which the CLI writes to stdout only under `CLAUDE_CODE_REMOTE`, never set here, but which is recognised all the same
//!   ([`parse_active_goal_value`]);
//! - and met, impossible, or cleared by an unrecoverable error: NOTHING on stdout. Only the CLI's own transcript records those, as
//!   `attachment` rows of type `goal_status` ([`parse_goal_status_row`]; `goal_transcript.rs` reads them).
//!
//! [`ClaudeGoalTracker`] holds what this session last emitted, seeded from the host's `known_goal`, and decides what earns a
//! `thread.goal.updated` (goals §6): a real change of state only, and `progress` at most once per 30 s.
//!
//! Pure: no filesystem, no timers. The normaliser feeds it frame by frame, and the session hands it what the transcript said.
use orq_agent_host_boxes_1::agent_host::adapter::Clock;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentGoal, AgentGoalChange, AgentGoalStatus, GoalUpdatedPayload, parse_agent_goal, same_goal_state,
};
use rt::date::Date;
use rt::json::{self, Value};
use rt::{num, str16};
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// At most one `progress` update per this window, per thread (goals §6).
const GOAL_PROGRESS_THROTTLE_MS: i64 = 30_000;
/// The phase of a goal whose evaluation the CLI deferred because background work (a subagent, a background shell) was still running at
/// turn end (goals §3.1): it is re-evaluated only once a later turn ends with nothing in the background.
pub const GOAL_WAITING_BACKGROUND_PHASE: &str = "waiting-background";

/// `local_command_run.command` on the `/goal` command's own output frame.
pub const GOAL_COMMAND_NAME: &str = "goal";

/// How a "not met" check starts: the CLI's `Stop` + ` hook feedback:\n`.
const STOP_HOOK_FEEDBACK_PREFIX: &str = "Stop hook feedback:\n";

/// How a deferred evaluation's check-in starts.
const GOAL_CHECK_IN_PREFIX: &str = "Goal check-in: «";

/// Where the CLI cuts the condition quoted in a Stop-hook feedback once the conversation already holds it whole: 500 UTF-16 units (one
/// fewer when that would split a surrogate pair), then `… [+<n> chars]`.
const STOP_HOOK_CONDITION_CUT: usize = 500;
// --- The /goal command's output (goals §6.1.2) ---

/// What one `/goal` output says.
#[derive(Clone, Debug, PartialEq)]
pub enum ClaudeGoalCommandOutput {
    Set {
        objective: String,
    },
    Cleared {
        objective: String,
    },
    /// No goal is set.
    None,
    Active {
        objective: String,
        rounds: f64,
        last_check: Option<String>,
    },
    /// A refusal or anything else: no goal change.
    Other,
}

const GOAL_SET_PREFIX: &str = "Goal set: ";
const GOAL_CLEARED_PREFIX: &str = "Goal cleared: ";
const GOAL_ACTIVE_PREFIX: &str = "Goal active: ";
const NO_GOAL_SET: &str = "No goal set";
/// Read the text the CLI prints for `/goal` (Claude Code 2.1.280):
///
/// - `Goal set: <cond>`: a set, and a replace prints exactly the same;
/// - `Goal cleared: <cond>` / `No goal set`: `/goal clear` (or `stop`, `off`, `reset`, `none`, `cancel`, any case);
/// - `No goal set. Usage: …` / `Goal active: <cond> (not yet evaluated|<n> turn[s])[\nLast check: <reason>]`: a bare `/goal`;
/// - the two refusals (`Goal condition is limited to 4000 characters (got <n>)`, `/goal can't run while hooks are restricted …`) and
///   anything else: `Other`.
///
/// `tracked_objective` anchors the `Goal active:` parse, because a condition may itself contain `(…)`.
pub fn parse_goal_command_output(text: &str, tracked_objective: Option<&str>) -> ClaudeGoalCommandOutput {
    let body = str16::trim(text);
    if let Some(rest) = body.strip_prefix(GOAL_SET_PREFIX) {
        let objective = str16::trim(rest).to_owned();
        return if objective.is_empty() { ClaudeGoalCommandOutput::Other } else { ClaudeGoalCommandOutput::Set { objective } };
    }
    if let Some(rest) = body.strip_prefix(GOAL_CLEARED_PREFIX) {
        let objective = str16::trim(rest).to_owned();
        return if objective.is_empty() { ClaudeGoalCommandOutput::None } else { ClaudeGoalCommandOutput::Cleared { objective } };
    }
    if body.strip_prefix(NO_GOAL_SET).is_some_and(|rest| rest.is_empty() || rest.starts_with('.')) {
        return ClaudeGoalCommandOutput::None;
    }
    if let Some(rest) = body.strip_prefix(GOAL_ACTIVE_PREFIX) {
        return parse_goal_active(rest, tracked_objective).unwrap_or(ClaudeGoalCommandOutput::Other);
    }
    ClaudeGoalCommandOutput::Other
}

fn parse_goal_active(rest: &str, tracked_objective: Option<&str>) -> Option<ClaudeGoalCommandOutput> {
    let active = |objective: &str, (rounds, last_check): (f64, Option<String>)| ClaudeGoalCommandOutput::Active {
        objective: objective.to_owned(),
        rounds,
        last_check,
    };
    if let Some(tracked) = tracked_objective
        && let Some(suffix) = rest.strip_prefix(tracked).and_then(|rest| rest.strip_prefix(' ')).and_then(parse_goal_active_suffix)
    {
        return Some(active(tracked, suffix));
    }
    // Otherwise the FIRST ` (` whose remainder is a whole status suffix: a condition's own parentheses are followed by more condition,
    // never by the end of the text or a `Last check:` line.
    for (at, _) in rest.match_indices(" (") {
        if at == 0 {
            return None;
        }
        if let Some(suffix) = parse_goal_active_suffix(&rest[at + 1..]) {
            return Some(active(&rest[..at], suffix));
        }
    }
    None
}

/// `(not yet evaluated)` or `(<n> turn[s])`, then an optional `\nLast check: <reason>`: the rounds and the last check.
fn parse_goal_active_suffix(suffix: &str) -> Option<(f64, Option<String>)> {
    let matched = rt::re!(r"^\((?:not yet evaluated|(\d+) turns?)\)(?:\nLast check: ([\s\S]*))?$").exec(suffix)?;
    let rounds = matched.get(1).map_or(0.0, |digits| num::parse_int(digits, 10));
    let last_check = matched.get(2).map(str16::trim).filter(|reason| !reason.is_empty());
    Some((if rounds.is_finite() { rounds } else { 0.0 }, last_check.map(str::to_owned)))
}
/// A local command's printed text: the text blocks of the frame's content, or, when those are empty, `local_command_source` without its
/// `<local-command-stdout>` tags (goals §6.1.2).
pub fn local_command_output_text(content: Option<&Value>, source: Option<&Value>) -> Option<String> {
    if let Some(blocks) = content.and_then(Value::as_array) {
        let text: String = blocks
            .iter()
            .filter(|block| json::get_str(block, &["type"]) == Some("text"))
            .filter_map(|block| json::get_str(block, &["text"]))
            .collect();
        let text = str16::trim(&text);
        if !text.is_empty() {
            return Some(text.to_owned());
        }
    }
    let tags = rt::re!(r"<local-command-(stdout|stderr)>([\s\S]*?)<\/local-command-\1>", "g");
    let text = tags.replace_with(source?.as_str()?, |tag| tag.str(2).to_owned());
    let text = str16::trim(&text);
    (!text.is_empty()).then(|| text.to_owned())
}

// --- Stop-hook feedback and the check-in (goals §6.1.3) ---

/// What [`match_goal_stop_hook_feedback`] reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalStopHookFeedback {
    /// The evaluator's; may be empty.
    pub reason: String,
}

/// The evaluator's reason, when `text` is a `Stop hook feedback:\n[<cond>]: <reason>` frame whose condition is `objective`: equal, or cut
/// by the CLI to a prefix of it. `None` for any other hook's feedback and for any other text.
///
/// The condition is user text and may contain `]: ` itself, so every candidate end is tried against the objective rather than the first
/// one taken on trust.
pub fn match_goal_stop_hook_feedback(text: &str, objective: &str) -> Option<GoalStopHookFeedback> {
    let rest = text.strip_prefix(STOP_HOOK_FEEDBACK_PREFIX)?.strip_prefix('[')?;
    if objective.is_empty() {
        return None;
    }
    let mut from = 0;
    while let Some(at) = rest[from..].find("]: ").map(|at| from + at) {
        if quotes_condition(&rest[..at], objective) {
            return Some(GoalStopHookFeedback { reason: str16::trim(&rest[at + 3..]).to_owned() });
        }
        from = at + 1;
    }
    None
}

fn quotes_condition(quoted: &str, objective: &str) -> bool {
    if quoted == objective {
        return true;
    }
    let proper_prefix = |text: &str| text.len() < objective.len() && objective.starts_with(text);
    // How the CLI marks a cut condition: `…`, optionally `… [+<n> chars]`.
    let cut = rt::re!(r"(?:…|\.\.\.)(?:\s*\[\+\d+ chars?\])?$").replace(quoted, "");
    if cut != quoted {
        return !cut.is_empty() && proper_prefix(&cut);
    }
    // A cut without its marker (an older spelling) is only ever the cut length.
    str16::len(quoted) >= STOP_HOOK_CONDITION_CUT - 1 && proper_prefix(quoted)
}

/// The turn-end deferral's own words: the only check-in that means background work.
const CHECK_IN_BACKGROUND_RUNNING: &str = "because background work is still running";
/// What [`parse_goal_check_in`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoalCheckIn {
    pub background_running: bool,
}

/// A `Goal check-in: «<cond>» is still active…` frame, the CLI nudging its model about a goal it has not evaluated. Only the deferral
/// check-in ("… because background work is still running:") means background work; the idle one ("that work is no longer running") and
/// the re-prompt after a turn an API error cut short ("The last turn ended before the goal could be evaluated: …") mean the opposite, so
/// anything else reads as not waiting.
pub fn parse_goal_check_in(text: &str) -> Option<GoalCheckIn> {
    text.starts_with(GOAL_CHECK_IN_PREFIX).then(|| GoalCheckIn { background_running: text.contains(CHECK_IN_BACKGROUND_RUNNING) })
}

// --- active_goal (goals §6.1.6) ---

/// The last instant a `Date` can hold (ECMA-262 §21.4.1.22, TimeClip).
const MAX_DATE_MS: f64 = 8.64e15;

fn trimmed_text(value: Option<&Value>) -> Option<String> {
    value?.as_str().map(str16::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}
/// An `active_goal` frame's `value`, read field-wise.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeActiveGoal {
    pub condition: String,
    /// A whole number, 0 or more.
    pub iterations: f64,
    /// `set_at` (epoch ms) as ISO.
    pub set_at: Option<String>,
    pub last_reason: Option<String>,
}

/// `Some(None)` (TS's `null`) when the frame says the goal is gone: its `value` is `null`, or absent (`None` here), the CLI's internal
/// `undefined`. `None` (TS's `undefined`) for a value that is not a goal at all, which is ignored rather than guessed at.
pub fn parse_active_goal_value(value: Option<&Value>) -> Option<Option<ClaudeActiveGoal>> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Some(None);
    };
    let record = value.as_object()?;
    let condition = record.get("condition")?.as_str().filter(|condition| !condition.is_empty())?.to_owned();
    let iterations = record.get("iterations")?.as_f64().filter(|n| num::is_integer(*n) && *n >= 0.0)?;
    // Past ±8.64e15 ms a Date is invalid and `toISOString()` THROWS: a malformed stamp is dropped, never allowed to take the frame down
    // with it.
    let set_at = record.get("set_at").and_then(Value::as_f64).filter(|ms| *ms > 0.0 && *ms <= MAX_DATE_MS);
    Some(Some(ClaudeActiveGoal {
        condition,
        iterations,
        set_at: set_at.and_then(|ms| Date::new(ms).to_iso_string().ok()),
        last_reason: trimmed_text(record.get("last_reason")),
    }))
}

// --- The transcript's goal_status rows (goals §3.1, §6.1.4-5) ---

/// One `{type: "attachment", attachment: {type: "goal_status", …}}` row. The CLI writes one for every goal event, stdout or not:
///
/// | row | written by |
/// |---|---|
/// | `{met: false, sentinel: true, condition}` | a set, and a compaction that keeps the goal |
/// | `{met: false, condition, reason}` | a "not met" check (also on stdout, as Stop-hook feedback) |
/// | `{met: true, condition, reason, iterations, durationMs, tokens}` | met: transcript only |
/// | `{met: false, failed: true, condition, reason, iterations, durationMs, tokens}` | judged impossible: transcript only |
/// | `{met: true, sentinel: true, condition}` | `/goal clear`, and a clear by an unrecoverable error, the latter transcript only |
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeGoalStatusRow {
    pub met: bool,
    pub sentinel: bool,
    pub failed: bool,
    /// `""` when the row names none; the restore rule reads that as no goal.
    pub condition: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iterations: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<f64>,
}

fn count(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
}
/// A transcript row as a [`ClaudeGoalStatusRow`], or `None` for every other row.
pub fn parse_goal_status_row(value: &Value) -> Option<ClaudeGoalStatusRow> {
    if json::get_str(value, &["type"]) != Some("attachment") {
        return None;
    }
    let attachment = json::get_object(value, &["attachment"])?;
    if attachment.get("type").and_then(Value::as_str) != Some("goal_status") {
        return None;
    }
    let flag = |key: &str| attachment.get(key) == Some(&Value::Bool(true));
    Some(ClaudeGoalStatusRow {
        met: flag("met"),
        sentinel: flag("sentinel"),
        failed: flag("failed"),
        condition: attachment.get("condition").and_then(Value::as_str).unwrap_or_default().to_owned(),
        reason: trimmed_text(attachment.get("reason")),
        iterations: count(attachment.get("iterations")),
        duration_ms: count(attachment.get("durationMs")),
        tokens: count(attachment.get("tokens")),
    })
}

/// What a resumed CLI makes of its transcript's goal (goals §6.1.5).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ClaudeTranscriptGoal {
    /// No `goal_status` row that names a goal: nothing is re-armed.
    None,
    /// The last row ended the goal: met, impossible, or cleared (`met` sentinel).
    Ended { row: ClaudeGoalStatusRow },
    /// The last row left it running: the CLI re-arms it, `iterations: 0`.
    Active { objective: String },
}

/// `restoreGoalFromTranscript`'s rule, which `--resume` runs: the LAST `goal_status` row decides. Met or failed means no goal, anything
/// else re-arms its condition (Claude Code 2.1.280, `cAt`).
pub fn transcript_goal_from_last_row(row: Option<&ClaudeGoalStatusRow>) -> ClaudeTranscriptGoal {
    match row {
        Some(row) if row.met || row.failed => ClaudeTranscriptGoal::Ended { row: row.clone() },
        Some(row) if !row.condition.is_empty() => ClaudeTranscriptGoal::Active { objective: row.condition.clone() },
        _ => ClaudeTranscriptGoal::None,
    }
}

/// What a `goal_status` row that ends a goal means (`Achieved`, `Failed` or `Cleared`, never another): met, judged impossible, or a `met`
/// sentinel, a clear (by `/goal clear`, or by an unrecoverable error, the transcript-only path). `None` for a row that ends nothing.
pub fn goal_ending_of(row: &ClaudeGoalStatusRow) -> Option<AgentGoalChange> {
    if row.failed {
        return Some(AgentGoalChange::Failed);
    }
    row.met.then_some(if row.sentinel { AgentGoalChange::Cleared } else { AgentGoalChange::Achieved })
}

// --- Revising a goal ---

/// [`revise_goal`]'s second argument: `None` keeps a field; `Some(None)` (or an empty string) drops one that can be dropped.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GoalRevision {
    pub status: Option<AgentGoalStatus>,
    pub rounds: Option<f64>,
    pub last_check: Option<Option<String>>,
    pub phase: Option<Option<String>>,
}

/// `goal` with some fields replaced. Always a fresh object.
pub fn revise_goal(goal: &AgentGoal, patch: GoalRevision) -> AgentGoal {
    let text = |patch: Option<Option<String>>, kept: &Option<String>| match patch {
        None => kept.clone(),
        Some(next) => next.filter(|text| !text.is_empty()),
    };
    AgentGoal {
        status: patch.status.unwrap_or(goal.status),
        rounds: patch.rounds.or(goal.rounds),
        last_check: text(patch.last_check, &goal.last_check),
        phase: text(patch.phase, &goal.phase),
        ..goal.clone()
    }
}

/// The goal as it ended: the `previous` of an `achieved`, `failed` or `cleared` update (`ending` is one of those; goals §4.1, §6.1.4). A
/// phase means nothing once the goal is over. Met and impossible take the CLI's own totals from the row (`iterations` → rounds,
/// `duration_ms` → elapsed, `tokens`), and the evaluator's verdict becomes the last check.
pub fn ended_goal(goal: &AgentGoal, ending: AgentGoalChange, row: Option<&ClaudeGoalStatusRow>) -> AgentGoal {
    let row = row.filter(|_| ending != AgentGoalChange::Cleared);
    let Some(row) = row else {
        return revise_goal(goal, GoalRevision { phase: Some(None), ..Default::default() });
    };
    let achieved = ending == AgentGoalChange::Achieved;
    let ended = revise_goal(
        goal,
        GoalRevision {
            status: Some(if achieved { AgentGoalStatus::Complete } else { AgentGoalStatus::Failed }),
            phase: Some(None),
            // A met goal's last word is the evaluator's "met", never an older "not met".
            last_check: row.reason.clone().map(Some).or(achieved.then_some(None)),
            rounds: row.iterations,
        },
    );
    AgentGoal { tokens_used: row.tokens.or(ended.tokens_used), elapsed_ms: row.duration_ms.or(ended.elapsed_ms), ..ended }
}

// --- The tracker (goals §6) ---

/// What [`ClaudeGoalTracker::apply`] decided.
#[derive(Clone, Debug, PartialEq)]
pub enum ClaudeGoalDecision {
    Emit {
        payload: GoalUpdatedPayload,
    },
    /// A throttled `progress`, due for [`ClaudeGoalTracker::flush_progress`] at `due_at_ms`.
    Deferred {
        due_at_ms: i64,
    },
    Unchanged,
}

/// What a [`ClaudeGoalTracker`] starts from.
#[derive(Clone)]
pub struct ClaudeGoalTrackerOptions {
    pub clock: Rc<dyn Clock>,
    /// The fold's goal when the session starts (goals §5.3).
    pub known_goal: Option<AgentGoal>,
}

/// The goal of one Claude session, twice over: [`Self::goal`] is the latest the provider has said, what every next change is computed
/// from, and [`Self::last_emitted`] is the last one sent to the host, i.e. what the fold holds. They differ only while a throttled
/// `progress` is pending. `&self` methods over cells: the normaliser owns it and the session reads it.
pub struct ClaudeGoalTracker {
    clock: Rc<dyn Clock>,
    current: RefCell<Option<AgentGoal>>,
    emitted: RefCell<Option<AgentGoal>>,
    last_progress_at_ms: Cell<Option<i64>>,
    progress_due_at_ms: Cell<Option<i64>>,
}

impl ClaudeGoalTracker {
    /// `new ClaudeGoalTracker(options)`.
    pub fn new(options: ClaudeGoalTrackerOptions) -> Self {
        // Through the parser: nothing from another process reaches typed code raw.
        let known = options.known_goal.and_then(|known| parse_agent_goal(&json::to_value(&known)));
        Self {
            clock: options.clock,
            current: RefCell::new(known.clone()),
            emitted: RefCell::new(known),
            last_progress_at_ms: Cell::new(None),
            progress_due_at_ms: Cell::new(None),
        }
    }

    /// The latest the provider has said.
    pub fn goal(&self) -> Option<AgentGoal> {
        self.current.borrow().clone()
    }

    /// The last goal sent to the host.
    pub fn last_emitted(&self) -> Option<AgentGoal> {
        self.emitted.borrow().clone()
    }

    /// When the deferred `progress` is due, if one is.
    pub fn pending_progress_due_at_ms(&self) -> Option<i64> {
        self.progress_due_at_ms.get()
    }

    /// Record what the provider just said and decide whether it is news: `achieved`, `failed` and `cleared` always are; anything else only
    /// when `same_goal_state` says the state moved; and a `progress` at most once per throttle window: a later one is kept and flushed
    /// when due, never dropped. A status or objective change is never throttled, and neither is an `immediate` one (TS's
    /// `options.immediate`): a session that is going away has no timer left to flush it with.
    pub fn apply(
        &self,
        change: AgentGoalChange,
        next: Option<AgentGoal>,
        previous: Option<AgentGoal>,
        immediate: bool,
    ) -> ClaudeGoalDecision {
        self.current.replace(next.clone());
        let terminal = matches!(change, AgentGoalChange::Achieved | AgentGoalChange::Failed | AgentGoalChange::Cleared);
        if !terminal && same_goal_state(self.emitted.borrow().as_ref(), next.as_ref()) {
            self.progress_due_at_ms.set(None);
            return ClaudeGoalDecision::Unchanged;
        }
        if change == AgentGoalChange::Progress
            && !immediate
            && let Some(last) = self.last_progress_at_ms.get()
        {
            let due_at_ms = last + GOAL_PROGRESS_THROTTLE_MS;
            if self.clock.now().ms().is_some_and(|now| now < due_at_ms) {
                self.progress_due_at_ms.set(Some(due_at_ms));
                return ClaudeGoalDecision::Deferred { due_at_ms };
            }
        }
        self.commit(change, next, previous)
    }

    /// Emit the deferred `progress`, if the state still differs from what was sent.
    pub fn flush_progress(&self) -> ClaudeGoalDecision {
        if self.progress_due_at_ms.take().is_none() {
            return ClaudeGoalDecision::Unchanged;
        }
        if same_goal_state(self.emitted.borrow().as_ref(), self.current.borrow().as_ref()) {
            return ClaudeGoalDecision::Unchanged;
        }
        self.commit(AgentGoalChange::Progress, self.goal(), None)
    }

    fn commit(&self, change: AgentGoalChange, next: Option<AgentGoal>, previous: Option<AgentGoal>) -> ClaudeGoalDecision {
        self.emitted.replace(next.clone());
        self.progress_due_at_ms.set(None);
        if change == AgentGoalChange::Progress {
            self.last_progress_at_ms.set(self.clock.now().ms());
        }
        ClaudeGoalDecision::Emit { payload: GoalUpdatedPayload { goal: next, change, previous } }
    }
}

#[cfg(test)]
#[path = "goal_test.rs"]
mod goal_test;
