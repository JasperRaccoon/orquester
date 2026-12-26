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
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentGoal, AgentGoalChange, AgentGoalStatus, GoalUpdatedPayload, parse_agent_goal};
use rt::json::{self, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The phase of a goal whose evaluation the CLI deferred because background work (a subagent, a background shell) was still running at
/// turn end (goals §3.1): it is re-evaluated only once a later turn ends with nothing in the background.
pub const GOAL_WAITING_BACKGROUND_PHASE: &str = "waiting-background";

/// `local_command_run.command` on the `/goal` command's own output frame.
pub const GOAL_COMMAND_NAME: &str = "goal";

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
    todo!()
}

/// A local command's printed text: the text blocks of the frame's content, or, when those are empty, `local_command_source` without its
/// `<local-command-stdout>` tags (goals §6.1.2).
pub fn local_command_output_text(content: Option<&Value>, source: Option<&Value>) -> Option<String> {
    todo!()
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
    todo!()
}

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
    todo!()
}

// --- active_goal (goals §6.1.6) ---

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
    todo!()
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
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeGoalStatusRow {
    pub met: bool,
    pub sentinel: bool,
    pub failed: bool,
    /// `""` when the row names none; the restore rule reads that as no goal.
    pub condition: String,
    pub reason: Option<String>,
    pub iterations: Option<f64>,
    pub duration_ms: Option<f64>,
    pub tokens: Option<f64>,
}

/// A transcript row as a [`ClaudeGoalStatusRow`], or `None` for every other row.
pub fn parse_goal_status_row(value: &Value) -> Option<ClaudeGoalStatusRow> {
    todo!()
}

/// What a resumed CLI makes of its transcript's goal (goals §6.1.5).
#[derive(Clone, Debug, PartialEq)]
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
    todo!()
}

/// What a `goal_status` row that ends a goal means (`Achieved`, `Failed` or `Cleared`, never another): met, judged impossible, or a `met`
/// sentinel, a clear (by `/goal clear`, or by an unrecoverable error, the transcript-only path). `None` for a row that ends nothing.
pub fn goal_ending_of(row: &ClaudeGoalStatusRow) -> Option<AgentGoalChange> {
    todo!()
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
    todo!()
}

/// The goal as it ended: the `previous` of an `achieved`, `failed` or `cleared` update (`ending` is one of those; goals §4.1, §6.1.4). A
/// phase means nothing once the goal is over. Met and impossible take the CLI's own totals from the row (`iterations` → rounds,
/// `duration_ms` → elapsed, `tokens`), and the evaluator's verdict becomes the last check.
pub fn ended_goal(goal: &AgentGoal, ending: AgentGoalChange, row: Option<&ClaudeGoalStatusRow>) -> AgentGoal {
    todo!()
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
    pub fn apply(&self, change: AgentGoalChange, next: Option<AgentGoal>, previous: Option<AgentGoal>, immediate: bool) -> ClaudeGoalDecision {
        todo!()
    }

    /// Emit the deferred `progress`, if the state still differs from what was sent.
    pub fn flush_progress(&self) -> ClaudeGoalDecision {
        todo!()
    }
}
