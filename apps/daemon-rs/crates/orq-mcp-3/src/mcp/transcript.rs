//! Port of apps/daemon/src/mcp/transcript.ts
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPanelPhaseState, RuntimeSubagent, StartedTurn, ThreadActivityItem, ThreadItem, ThreadSnapshotPayload};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::rc::Rc;

rt::string_enum! {
    /// What a transcript lists besides messages, subagents, plans and file changes.
    pub enum TranscriptInclude { Reasoning = "reasoning", Tools = "tools", Activity = "activity" }
}

rt::string_enum! {
    /// [`TranscriptEntry::kind`].
    pub enum TranscriptEntryKind {
        User = "user",
        Assistant = "assistant",
        Reasoning = "reasoning",
        Tool = "tool",
        Approval = "approval",
        Question = "question",
        Subagent = "subagent",
        Plan = "plan",
        Changes = "changes",
        Compaction = "compaction",
        Error = "error",
        Warning = "warning",
        Info = "info",
    }
}

/// One of [`TranscriptEntry::attachments`]; the marker of a cut list has the type `omitted`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptAttachment {
    pub name: String,
    pub r#type: String,
}

/// A tool call, folded over its rows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptTool {
    pub r#type: String,
    pub title: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<Vec<String>>,
}

/// One of [`TranscriptEntry::files`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptFileChange {
    pub path: String,
    #[serde(with = "rt::serde_ext::int")]
    pub additions: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub deletions: i64,
}

/// One row of a transcript.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptEntry {
    pub turn: Option<i64>,
    pub turn_id: Option<String>,
    pub kind: TranscriptEntryKind,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `Some(true)` or absent, on an assistant row only: the provider marked it narration between tool calls (Codex's commentary),
    /// never the turn's answer while the turn has one; a turn with none ends on its last commentary, as the GUI's timeline does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commentary: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<TranscriptAttachment>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actionable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<TranscriptTool>,
    /// On a tool row only: where more of the call's output is read, by read_tool_output as `itemId`. The id of the latest of the
    /// call's rows whose payload the read cut (`payload.truncated`, §5.6) and the host stores whole (its completion or a denial, the
    /// row the GUI's "Load full output" reads); else, for a command that streamed output (`tool.output` rows of `command_output`,
    /// which only the host can join whole), its latest command row, or, for an entry built from its chunks alone in a drill-in, its
    /// latest chunk. Absent when the snapshot shows neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<RosterRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<TranscriptFileChange>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_tokens: Option<f64>,
}

impl TranscriptEntry {
    /// `{ turn, turnId, kind, createdAt }`, everything else absent.
    pub fn new(turn: Option<i64>, turn_id: Option<String>, kind: TranscriptEntryKind, created_at: impl Into<String>) -> Self {
        Self {
            turn,
            turn_id,
            kind,
            created_at: created_at.into(),
            agent_id: None,
            request_id: None,
            request_kind: None,
            text: None,
            commentary: None,
            attachments: None,
            actionable: None,
            decision: None,
            answered: None,
            questions: None,
            tool: None,
            output_item_id: None,
            subagent: None,
            files: None,
            state: None,
            before_tokens: None,
            after_tokens: None,
        }
    }
}

/// [`TranscriptOptions::unavailable`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TranscriptUnavailable {
    pub turns: (i64, i64),
    pub hint: String,
}

/// [`transcript_entries`]' options; `Default` reads nothing: set `turns` and `max_chars`.
#[derive(Clone, Copy, Debug, Default)]
pub struct TranscriptOptions<'a> {
    /// How many turns the read covers, and `before_turn` which ones: the range [`transcript_range`] names.
    pub turns: i64,
    pub before_turn: Option<i64>,
    /// A subagent's own timeline; empty reads as `None`.
    pub agent_id: Option<&'a str>,
    pub include: &'a [TranscriptInclude],
    /// The size budget for the WHOLE result (entries, turns, subagents and flags) in UTF-8 bytes of its JSON, as `ok()` counts (the
    /// name predates the unit). A result that fits it, with the hint it will carry about `unavailable` turns, if any, comes back
    /// whole. One that does not is shed to `TRANSCRIPT_HINT_BYTES` under it (and that hint's bytes more), which leaves room for the
    /// hint the caller adds, so the tool's whole answer keeps within `max_chars` either way.
    pub max_chars: i64,
    /// The turns of the range the snapshot could not supply whole (history), and the sentence the caller's hint says about them: the
    /// result reports the turns as `unavailable_turns` and holds back the sentence's bytes.
    pub unavailable: Option<&'a TranscriptUnavailable>,
    /// The thread's retained window, when the snapshot also carries the older rows a history page supplied. The actionable plan is
    /// judged on it alone, as the host judges it: a plan that aged out of the window is not the one implement_plan would send.
    /// Absent: the snapshot's items are the window.
    pub window_items: Option<&'a [ThreadItem]>,
}

/// [`transcript_entries`]' answer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptResult {
    pub entries: Vec<TranscriptEntry>,
    pub turn_count: i64,
    /// The started turns before the first turn this result delivers: the range's `start − 1`, or, when the shed dropped rows,
    /// `covered_turns.0 − 1`. `beforeTurn: olderTurns + 1` then reads the turns just before those, a turn whose rows the shed dropped
    /// included, so paging back never skips a turn, and always moves back.
    pub older_turns: i64,
    pub covered_turns: Option<(i64, i64)>,
    /// The first and last turn of the range that could not be read whole, only when some could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_turns: Option<(i64, i64)>,
    pub truncated: bool,
    pub subagents: Vec<RosterRow>,
    /// `Some(true)` or absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagents_truncated: Option<bool>,
}

/// One of [`WorkflowProgress::phases`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowProgressPhase {
    pub index: i64,
    pub title: String,
    pub state: AgentPanelPhaseState,
    pub agents: i64,
    pub settled: i64,
}

/// A workflow run's progress, on its coordinator's row: its member agents (one per slot, a retry being the same slot) counted by
/// status, and per phase (the GUI's grouping, `derive_agent_panel_model`), so a list shed of its members still says how far the run
/// got. `phases` is absent when the run declared none and no member names one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowProgress {
    pub agents: i64,
    pub statuses: IndexMap<String, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phases: Option<Vec<WorkflowProgressPhase>>,
}

/// A subagent in the transcript's roster and on its anchor. A workflow member names its coordinator (`parent_agent_id`), its phase
/// and, once retried, its attempt; a coordinator its workflow and the run's progress.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RosterRow {
    pub id: String,
    pub title: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WorkflowProgress>,
}

/// The room a shed result leaves under `max_chars` for the caller's `hint` field, key, quotes and comma included. A result with
/// `unavailable` turns leaves that sentence's bytes and a space more.
const TRANSCRIPT_HINT_BYTES: i64 = 320;
/// What a `hint` field adds to a result besides its text: `,"hint":""`.
const HINT_FIELD_BYTES: i64 = 10;
/// The subagent list's share of the room once a result is over it: the list takes whatever the transcript does not need, and never
/// less than this fraction when it needs it.
const ROSTER_SHARE: f64 = 0.25;
/// A tool's `detail` after the second shed: at most this many characters, the cut marked by the trailing "…".
const SHED_DETAIL_CHARS: i64 = 200;
/// A subagent's text wherever the tools show it (its title here, in the roster and on its anchor; its title, progress and error in a
/// session detail): at most this many code points, a cut marked the same way.
pub const SUBAGENT_TEXT_CHARS: i64 = 200;

/// [`grouped_roster`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GroupedRoster {
    pub rows: Vec<Rc<RuntimeSubagent>>,
    /// Each run's progress by its coordinator's id.
    pub progress: IndexMap<String, WorkflowProgress>,
}

/// The roster as the tools list it: in the host's order (first seen first), but each workflow coordinator followed by its members,
/// phase by phase and slot by slot (the GUI's grouping, `derive_agent_panel_model`), with each run's progress. A member whose
/// coordinator is not in the roster stays where it is. A roster with no workflow comes back as it is.
pub fn grouped_roster(roster: &[Rc<RuntimeSubagent>]) -> GroupedRoster {
    todo!()
}

/// A roster row's workflow fields: [`RosterRow`]'s of the same names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowFields {
    pub parent_agent_id: Option<String>,
    pub phase_index: Option<i64>,
    pub attempt: Option<i64>,
    pub workflow_name: Option<String>,
    pub workflow: Option<WorkflowProgress>,
}

/// A roster row's workflow fields, as both lists show them: each only when the host reported it, `attempt` once retried.
pub fn workflow_fields(r: &RuntimeSubagent, progress: &IndexMap<String, WorkflowProgress>) -> WorkflowFields {
    todo!()
}

/// [`proposed_plan`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct ProposedPlan {
    pub item: Rc<ThreadActivityItem>,
    pub actionable: bool,
}

/// The thread's latest proposed plan, and whether it is actionable: the host's own `has_actionable_proposed_plan` rule (the LATEST
/// plan, until a later user message implements it) judged on the snapshot just read. The ONE place the tools decide it: get_session's
/// `plan.actionable`, the transcript's plan rows and implement_plan's check. The summary's flag says the same one host poll late:
/// right after implement_plan it still flags the plan just sent, and right after a plan lands it does not flag it yet.
pub fn proposed_plan(items: &[ThreadItem]) -> Option<ProposedPlan> {
    todo!()
}

/// [`cut_tail`]'s answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CutTail<'a> {
    pub head: &'a str,
    pub saved: i64,
}

/// `text` without its shortest tail of whole code points whose JSON size is at least `need` bytes, and that size: one pass from the
/// end, over the lost tail only. The head is `text` itself when `need` ≤ 0, and "" when the whole text is not enough.
pub fn cut_tail(text: &str, need: i64) -> CutTail<'_> {
    todo!()
}

/// TS `Sized<T>` (a name Rust's prelude holds): a row with the bytes it adds to its JSON array (its own JSON plus the comma joining
/// it), measured once.
#[derive(Debug, PartialEq, Eq)]
pub struct SizedRow<'a, T> {
    pub row: &'a T,
    pub bytes: i64,
}

impl<T> Clone for SizedRow<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for SizedRow<'_, T> {}

/// Each row, measured.
pub fn sized<T: Serialize>(rows: &[T]) -> Vec<SizedRow<'_, T>> {
    todo!()
}

/// What [`fit_roster`] reads of a subagent row: a [`RosterRow`], or a session detail's own row type.
pub trait FitRosterRow {
    fn id(&self) -> &str;
    fn status(&self) -> &str;
    fn parent_agent_id(&self) -> Option<&str>;
}

impl FitRosterRow for RosterRow {
    fn id(&self) -> &str {
        &self.id
    }
    fn status(&self) -> &str {
        &self.status
    }
    fn parent_agent_id(&self) -> Option<&str> {
        self.parent_agent_id.as_deref()
    }
}

/// [`fit_roster`]'s answer: the rows kept, in their order, and their JSON's bytes, brackets excluded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FittedRoster<'a, T> {
    pub rows: Vec<&'a T>,
    pub bytes: i64,
    pub trimmed: bool,
}

/// A subagent list within `allowance` bytes (its JSON, brackets excluded): settled rows go first, then live ones (pending, running,
/// waiting), each first seen first. A member (a row whose `parent_agent_id` names another row of the list, a workflow's agent) goes
/// before the rows around it, and its parent only after the last of them: settled members, settled rows, live members, settled
/// parents, live rows. A parent kept keeps the run's progress, so a 100-agent workflow sheds to its coordinator before it crowds out
/// anything else. The one rule for both lists that shed subagents: the transcript's roster here and a session detail's `subagents`.
/// Pure, and linear: every row was measured once.
pub fn fit_roster<'a, T: FitRosterRow>(rows: &[SizedRow<'a, T>], allowance: i64) -> FittedRoster<'a, T> {
    todo!()
}

/// [`transcript_range`]'s answer, both ends included; empty when `end < start`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TranscriptRange {
    pub start: i64,
    pub end: i64,
}

/// The turns a read covers, by started-turn ordinal: the `turns` turns just before `before_turn`, else the latest `turns`: `end` =
/// `before_turn − 1` (default `turn_count`), `start` = max(1, end − turns + 1). The tool refuses a `before_turn` outside
/// 2..turn_count + 1; here one is clamped, so the range never leaves 1..turn_count. It is empty when the thread has no started turn.
pub fn transcript_range(turn_count: i64, turns: i64, before_turn: Option<i64>) -> TranscriptRange {
    todo!()
}

/// The turn an item belongs to: its own `turn_id`, else, for a turn's opening message, which the host writes with the idle session's
/// null turn id, the turn that names it back as `user_message_id`, its only link. The result borrows from the turns or the item.
pub fn item_turn_id<'a>(turns: &[StartedTurn<'a>]) -> impl Fn(&'a ThreadItem) -> Option<&'a str> + use<'a> {
    let opened: HashMap<&'a str, &'a str> = turns
        .iter()
        .filter_map(|started| Some((started.turn.user_message_id.as_deref().filter(|id| !id.is_empty())?, started.turn_id)))
        .collect();
    move |item| item.turn_id().or_else(|| opened.get(item.as_message()?.id.as_str()).copied())
}

/// The transcript of the turns `opts` names, folded as the GUI's timeline shows them and shed to `opts.max_chars`.
pub fn transcript_entries(snap: &ThreadSnapshotPayload, opts: TranscriptOptions<'_>) -> TranscriptResult {
    todo!()
}
