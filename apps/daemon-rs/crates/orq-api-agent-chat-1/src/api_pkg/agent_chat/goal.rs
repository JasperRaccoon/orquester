//! Port of packages/api/src/agent-chat/goal.ts
//!
//! Provider-native goals. A goal is the PROVIDER's: Claude's `/goal` Stop hook, Codex's thread
//! goal, Grok's goal workflow. Orquester only mirrors it: an adapter normalises what its provider says into
//! [`AgentGoal`] and emits `thread.goal.updated`, ingestion writes one `goal.updated` activity per update, and the fold
//! keeps the last one as the thread's [`ThreadGoal`].
//!
//! Every goal that reaches typed code from the wire or the disk goes through [`parse_agent_goal`] /
//! [`parse_goal_updated_payload`] / [`parse_thread_goal`] first: field-wise, unknown keys dropped, never an error.

use rt::json::record;
use rt::{num, str16};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// Where a goal stands. Closed: the parsers refuse any other spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentGoalStatus {
    Active,
    Paused,
    Blocked,
    BudgetLimited,
    UsageLimited,
    Complete,
    Failed,
}

/// Every [`AgentGoalStatus`]: what the parsers accept.
pub const AGENT_GOAL_STATUSES: [AgentGoalStatus; 7] = [
    AgentGoalStatus::Active,
    AgentGoalStatus::Paused,
    AgentGoalStatus::Blocked,
    AgentGoalStatus::BudgetLimited,
    AgentGoalStatus::UsageLimited,
    AgentGoalStatus::Complete,
    AgentGoalStatus::Failed,
];

impl AgentGoalStatus {
    /// The wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::BudgetLimited => "budget-limited",
            Self::UsageLimited => "usage-limited",
            Self::Complete => "complete",
            Self::Failed => "failed",
        }
    }
    /// The status spelled exactly `name`, or `None` (`GOAL_STATUSES.has(name)`).
    pub fn from_name(name: &str) -> Option<Self> {
        AGENT_GOAL_STATUSES.into_iter().find(|status| status.as_str() == name)
    }
}

impl std::fmt::Display for AgentGoalStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One provider-native goal, normalised. Everything but objective/status is optional.
///
/// The numbers are `f64`: the parsers keep any finite value ≥ 0 a provider sends, fractions included. Compare and
/// store the JSON form through `rt::json`, which writes whole ones as integers.
///
/// Reading one with serde is [`parse_agent_goal`]: an odd optional field is dropped, never the goal.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentGoal {
    pub objective: String,
    pub status: AgentGoalStatus,
    /// The provider's own id when it has one (Grok `goal_id`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    /// Free-text provider phase: Grok's `executing`/`idle`, and `planning` while its planner runs (a `planning: true`
    /// flag on `executing` frames); Claude's "waiting-background".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// Evaluation rounds so far: Claude's "not met" checks, Grok's worker rounds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rounds: Option<f64>,
    /// Why the last check said "not met" / the last event's detail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_used: Option<f64>,
    /// Absent is `None`; `Some(None)` is an explicit `null`, a goal without a budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<Option<f64>>,
    /// Active wall-clock time in ms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<f64>,
    /// When the goal was set (ISO).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set_at: Option<String>,
}

impl AgentGoal {
    /// `{ objective, status }`, every optional field absent. The base for `AgentGoal { rounds: …, ..AgentGoal::new(…) }`.
    pub fn new(objective: impl Into<String>, status: AgentGoalStatus) -> Self {
        AgentGoal {
            objective: objective.into(),
            status,
            goal_id: None,
            phase: None,
            rounds: None,
            last_check: None,
            tokens_used: None,
            token_budget: None,
            elapsed_ms: None,
            set_at: None,
        }
    }
}

/// What a `goal.updated` row says happened. Closed: the parsers refuse any other spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentGoalChange {
    Set,
    Replaced,
    Restored,
    Progress,
    Checked,
    Paused,
    Resumed,
    Blocked,
    Limited,
    Achieved,
    Failed,
    Cleared,
}

/// Every [`AgentGoalChange`]: what the parsers accept.
pub const AGENT_GOAL_CHANGES: [AgentGoalChange; 12] = [
    AgentGoalChange::Set,
    AgentGoalChange::Replaced,
    AgentGoalChange::Restored,
    AgentGoalChange::Progress,
    AgentGoalChange::Checked,
    AgentGoalChange::Paused,
    AgentGoalChange::Resumed,
    AgentGoalChange::Blocked,
    AgentGoalChange::Limited,
    AgentGoalChange::Achieved,
    AgentGoalChange::Failed,
    AgentGoalChange::Cleared,
];

impl AgentGoalChange {
    /// The wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Replaced => "replaced",
            Self::Restored => "restored",
            Self::Progress => "progress",
            Self::Checked => "checked",
            Self::Paused => "paused",
            Self::Resumed => "resumed",
            Self::Blocked => "blocked",
            Self::Limited => "limited",
            Self::Achieved => "achieved",
            Self::Failed => "failed",
            Self::Cleared => "cleared",
        }
    }
    /// The change spelled exactly `name`, or `None` (`GOAL_CHANGES.has(name)`).
    pub fn from_name(name: &str) -> Option<Self> {
        AGENT_GOAL_CHANGES.into_iter().find(|change| change.as_str() == name)
    }
}

impl std::fmt::Display for AgentGoalChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The folded goal: the last `goal.updated` row wins. `extends AgentGoal`: derefs to it, and is one flat JSON object.
/// Reading one with serde is [`parse_thread_goal`].
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoal {
    #[serde(flatten)]
    pub goal: AgentGoal,
    /// When the row that produced this state was written (ISO).
    pub updated_at: String,
}

impl std::ops::Deref for ThreadGoal {
    type Target = AgentGoal;
    fn deref(&self) -> &AgentGoal {
        &self.goal
    }
}

/// The activity kind every goal row is written under.
pub const GOAL_ACTIVITY_KIND: &str = "goal.updated";
/// A host `/goal` status answer (Codex): a visible info row.
pub const GOAL_STATUS_ACTIVITY_KIND: &str = "goal.status";
/// A host `/goal` command that failed: a visible error row.
pub const GOAL_COMMAND_FAILED_ACTIVITY_KIND: &str = "goal.command.failed";

/// Payload of a `goal.updated` activity (and of the runtime event). Reading one with serde is [`parse_goal_updated_payload`].
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalUpdatedPayload {
    /// The whole current goal, or null when the thread has none any more.
    pub goal: Option<AgentGoal>,
    pub change: AgentGoalChange,
    /// The goal as it ended, on achieved/failed/cleared rows whose `goal` is null.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<AgentGoal>,
}

fn non_empty_string(value: Option<&Value>) -> Option<String> {
    value?.as_str().filter(|text| !text.is_empty()).map(str::to_owned)
}

/// A finite number of at least 0; anything else is `None`.
pub fn non_negative_number(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
}

/// A goal read from anything (a provider-shaped payload, a persisted row, a snapshot), or `None` when it has no usable
/// objective (a non-empty string) or status (one of [`AGENT_GOAL_STATUSES`]). Every optional field is kept only when it
/// is well-formed (strings non-empty, numbers finite and ≥ 0, `tokenBudget` also `null`) and dropped otherwise; unknown
/// keys are dropped. For TS's `undefined` pass `Value::Null`: the same answer.
pub fn parse_agent_goal(value: &Value) -> Option<AgentGoal> {
    let value = record(Some(value))?;
    let objective = non_empty_string(value.get("objective"))?;
    let status = AgentGoalStatus::from_name(value.get("status")?.as_str()?)?;
    Some(AgentGoal {
        objective,
        status,
        goal_id: non_empty_string(value.get("goalId")),
        phase: non_empty_string(value.get("phase")),
        rounds: non_negative_number(value.get("rounds")),
        last_check: non_empty_string(value.get("lastCheck")),
        tokens_used: non_negative_number(value.get("tokensUsed")),
        token_budget: match value.get("tokenBudget") {
            Some(Value::Null) => Some(None),
            budget => non_negative_number(budget).map(Some),
        },
        elapsed_ms: non_negative_number(value.get("elapsedMs")),
        set_at: non_empty_string(value.get("setAt")),
    })
}

/// A `goal.updated` payload, or `None` when it is not one: `goal` must be there and be `null` or parse, and `change` must
/// be one of [`AGENT_GOAL_CHANGES`]. `previous` is kept when it parses and dropped when it does not.
pub fn parse_goal_updated_payload(value: &Value) -> Option<GoalUpdatedPayload> {
    let value = record(Some(value))?;
    let change = AgentGoalChange::from_name(value.get("change")?.as_str()?)?;
    let goal = match value.get("goal")? {
        Value::Null => None,
        goal => Some(parse_agent_goal(goal)?),
    };
    let previous = value.get("previous").and_then(parse_agent_goal);
    Some(GoalUpdatedPayload { goal, change, previous })
}

/// The folded goal as a snapshot or `state.json` carries it: a goal that parses plus the string `updatedAt` of the row
/// that produced it, or `None`.
pub fn parse_thread_goal(value: &Value) -> Option<ThreadGoal> {
    let updated_at = record(Some(value))?.get("updatedAt")?.as_str()?;
    let goal = parse_agent_goal(value)?;
    Some(ThreadGoal { goal, updated_at: updated_at.to_owned() })
}

/// Typed code reads these shapes by the parsers' rule only, a goal nested in another record included.
macro_rules! deserialize_by_parser {
    ($($shape:ident = $parser:ident, $what:literal;)+) => {$(
        impl<'de> Deserialize<'de> for $shape {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                $parser(&Value::deserialize(d)?).ok_or_else(|| serde::de::Error::custom($what))
            }
        }
    )+};
}
deserialize_by_parser! {
    AgentGoal = parse_agent_goal, "not a goal";
    ThreadGoal = parse_thread_goal, "not a thread goal";
    GoalUpdatedPayload = parse_goal_updated_payload, "not a goal update";
}

/// Free text a goal row's summary quotes (the objective, the last check) is cut to this many UTF-16 units, the last one
/// an ellipsis. The payload keeps the whole text; the summary is a row label and must stay one.
const GOAL_SUMMARY_TEXT_CHARS: usize = 200;

/// Cut to `GOAL_SUMMARY_TEXT_CHARS`, never splitting a surrogate pair.
pub fn clip_goal_text(text: &str) -> String {
    if str16::len(text) <= GOAL_SUMMARY_TEXT_CHARS {
        return text.to_owned();
    }
    let mut end = GOAL_SUMMARY_TEXT_CHARS - 1;
    if str16::char_code_at(text, end - 1).is_some_and(|last| (0xd800..=0xdbff).contains(&last)) {
        end -= 1;
    }
    format!("{}…", str16::trim_end(&str16::slice(text, 0, end as i64)))
}

/// The summary of a `goal.updated` row. It reads the current goal, or, on the achieved/failed/cleared rows whose
/// goal is null, the one that ended; a row naming neither still gets its bare label. The text it quotes is cut to
/// `GOAL_SUMMARY_TEXT_CHARS`.
pub fn goal_activity_summary(payload: &GoalUpdatedPayload) -> String {
    let subject = payload.goal.as_ref().or(payload.previous.as_ref());
    let naming = |label: &str, source: Option<&AgentGoal>| match source {
        None => label.to_owned(),
        Some(source) => format!("{label}: {}", clip_goal_text(&source.objective)),
    };
    let last_check = subject.and_then(|goal| goal.last_check.as_deref()).map(clip_goal_text);
    match payload.change {
        AgentGoalChange::Set => naming("Goal set", subject),
        AgentGoalChange::Replaced => naming("Goal replaced", subject),
        AgentGoalChange::Restored => naming("Goal restored", subject),
        AgentGoalChange::Progress => "Goal progress".to_owned(),
        AgentGoalChange::Checked => {
            let check = match subject.and_then(|goal| goal.rounds) {
                Some(rounds) => format!("Goal check {}: not met", num::to_string(rounds)),
                None => "Goal check: not met".to_owned(),
            };
            match last_check {
                Some(last_check) => format!("{check} — {last_check}"),
                None => check,
            }
        }
        AgentGoalChange::Paused => "Goal paused".to_owned(),
        AgentGoalChange::Resumed => "Goal resumed".to_owned(),
        AgentGoalChange::Blocked => match last_check {
            Some(last_check) => format!("Goal blocked: {last_check}"),
            None => "Goal blocked".to_owned(),
        },
        // Only a usage limit names itself; a budget is the provider's other limit, and Grok's `budget_exceeded` can
        // arrive before its status does.
        AgentGoalChange::Limited => match subject.map(|goal| goal.status) {
            Some(AgentGoalStatus::UsageLimited) => "Goal stopped: usage limit reached".to_owned(),
            _ => "Goal stopped: token budget reached".to_owned(),
        },
        AgentGoalChange::Achieved => naming("Goal achieved", subject),
        AgentGoalChange::Failed => match last_check {
            Some(last_check) => format!("Goal can't be met: {last_check}"),
            None => "Goal can't be met".to_owned(),
        },
        AgentGoalChange::Cleared => naming("Goal cleared", payload.previous.as_ref()),
    }
}

/// A change the timeline does not show as a row of its own: `progress` only.
pub fn is_hidden_goal_change(change: AgentGoalChange) -> bool {
    change == AgentGoalChange::Progress
}

/// The change a move to `to` names: never `progress`, which the timeline hides.
pub fn goal_status_change(to: AgentGoalStatus) -> AgentGoalChange {
    match to {
        AgentGoalStatus::Active => AgentGoalChange::Resumed,
        AgentGoalStatus::Paused => AgentGoalChange::Paused,
        AgentGoalStatus::Blocked => AgentGoalChange::Blocked,
        AgentGoalStatus::BudgetLimited | AgentGoalStatus::UsageLimited => AgentGoalChange::Limited,
        AgentGoalStatus::Complete => AgentGoalChange::Achieved,
        AgentGoalStatus::Failed => AgentGoalChange::Failed,
    }
}

/// A goal that is still being worked towards. The chip and the tab marker show exactly these. No goal is not one.
pub fn is_unfinished_goal(goal: Option<&AgentGoal>) -> bool {
    goal.is_some_and(|goal| goal.status != AgentGoalStatus::Complete && goal.status != AgentGoalStatus::Failed)
}

/// Whether two goals are the same STATE (objective, status, rounds, phase and last check), which is what an adapter
/// compares before it emits, so a provider repeating itself produces no row. Counters, ids and times are not state.
/// No goal equals no goal.
pub fn same_goal_state(a: Option<&AgentGoal>, b: Option<&AgentGoal>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return a.is_none() && b.is_none();
    };
    a.objective == b.objective
        && a.status == b.status
        && a.rounds == b.rounds
        && a.phase == b.phase
        && a.last_check == b.last_check
}

/// Whether typed text is a `/goal …` command: the trimmed text is `/goal` followed by whitespace or
/// nothing, in any case; `/goals` is not one. Where goals are the host's to parse (`capabilities.goals.command ===
/// "host"`, Codex) such a text is a goal command and never a prompt; where the provider parses it (Claude, Grok) it is
/// an ordinary one. The ONE recognition rule: the host's parser, the composer's send path and the MCP's `send_message`
/// all decide by it.
pub fn is_goal_command_text(text: &str) -> bool {
    rt::re!(r"^\/goal(?:\s|$)", "i").test(str16::trim(text))
}

// goal.test.ts itself is ported in orq-api-agent-chat-3: it covers `parse_goal_support` too.
#[cfg(test)]
#[path = "goal_serde_test.rs"]
mod goal_serde_test;
