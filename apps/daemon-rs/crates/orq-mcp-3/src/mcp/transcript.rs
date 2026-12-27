//! Port of apps/daemon/src/mcp/transcript.ts
use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ACTIVE_SUBAGENT_STATUSES, AgentPanelPhaseState, AttachmentRef, CALL_ROW_KINDS, CheckpointFile, GOAL_ACTIVITY_KIND, GOAL_COMMAND_FAILED_ACTIVITY_KIND, GOAL_STATUS_ACTIVITY_KIND,
    RuntimeSubagent, RuntimeSubagentAgentKind, RuntimeSubagentKind, StartedTurn, ThreadActivityItem, ThreadActivityTone, ThreadItem, ThreadMessageKind,
    ThreadMessageRole, ThreadSnapshotPayload, anchors_call, command_display_detail, compaction_marker_state, derive_agent_panel_model,
    is_agent_owned_activity, is_compaction_activity, is_hidden_goal_change, is_plan_implementation_message, parse_goal_updated_payload,
    re_emitted_assistant_copies, repairs_re_emitted_assistant_copies, started_turns,
};
use orq_mcp_1::mcp::result::{cap_text, clip_text, result_bytes};
use rt::json::{self, Map, Value};
use rt::str16;
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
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

/// A tool call, folded over its rows. Its JSON lists `command`, `detail` and `changedFiles` in the order the rows first gave them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptTool {
    pub r#type: String,
    pub title: String,
    pub status: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub changed_files: Option<Vec<String>>,
    /// Kept by the setters; a field set without them is listed after the others.
    #[serde(skip)]
    pub given: GivenOrder,
}

/// The optional keys of a [`TranscriptTool`] in the order they were given. It takes no part in equality, as key order takes none.
#[derive(Clone, Debug, Default)]
pub struct GivenOrder(Vec<&'static str>);

impl PartialEq for GivenOrder {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for GivenOrder {}

impl GivenOrder {
    fn note(&mut self, key: &'static str) {
        if !self.0.contains(&key) {
            self.0.push(key);
        }
    }
}

impl TranscriptTool {
    fn set_command(&mut self, command: &str) {
        self.command = Some(command.into());
        self.given.note("command");
    }
    fn set_detail(&mut self, detail: String) {
        self.detail = Some(detail);
        self.given.note("detail");
    }
    fn set_changed_files(&mut self, changed: Vec<String>) {
        self.changed_files = Some(changed);
        self.given.note("changedFiles");
    }
}

impl Serialize for TranscriptTool {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", &self.r#type)?;
        map.serialize_entry("title", &self.title)?;
        map.serialize_entry("status", &self.status)?;
        let mut order = self.given.clone();
        ["command", "detail", "changedFiles"].into_iter().for_each(|key| order.note(key));
        for key in order.0 {
            match key {
                "command" => self.command.iter().try_for_each(|command| map.serialize_entry(key, command))?,
                "detail" => self.detail.iter().try_for_each(|detail| map.serialize_entry(key, detail))?,
                _ => self.changed_files.iter().try_for_each(|changed| map.serialize_entry(key, changed))?,
            }
        }
        map.end()
    }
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

/// The rows of a call's lifecycle.
const TOOL_KINDS: &[&str] = &["tool.started", "tool.updated", "tool.completed", "tool.denied"];
/// A hook's start and progress are provider bookkeeping, as its successful completion is (below); the GUI keeps only a completion that
/// failed or was cancelled.
const SKIPPED_ACTIVITY: &[&str] = &[
    "tool.progress",
    "turn.proposed.delta",
    "turn.plan.updated",
    "hook.started",
    "hook.progress",
    "context-window.updated",
    "checkpoint.captured",
    "background.requested",
    "task-stop.requested",
    "task.progress",
    "task.updated",
];
/// A line of its own in the GUI's timeline, read as its summary: an `info` entry. An account or profile switch, a model reroute, and
/// every goal row the GUI shows (goals §8.4; [`is_hidden_goal_row`] is the one it does not): the provider's goal updates, set to
/// cleared, and a host `/goal`'s answer. One with the error tone (a goal that can't be met, a `/goal` command that failed) is an error
/// row first, as the GUI draws it.
const INFO_ACTIVITY: &[&str] = &[
    "session.identity-changed",
    "session.profile-changed",
    "model.rerouted",
    GOAL_ACTIVITY_KIND,
    GOAL_STATUS_ACTIVITY_KIND,
    GOAL_COMMAND_FAILED_ACTIVITY_KIND,
];

/// The goal row the GUI never shows, whatever else it shows (goals §8.4): a `progress` tick, the goal's heartbeat. Written under one
/// stable id per thread (`goal-progress:<threadId>`) and replaced in place, it is the goal's latest state, not the conversation.
/// Hidden only when its payload parses, as in the GUI: a goal row it cannot read is its generic row there, summary and all (goals §9),
/// and an `info` entry here.
fn is_hidden_goal_row(a: &ThreadActivityItem) -> bool {
    a.activity_kind == GOAL_ACTIVITY_KIND && parse_goal_updated_payload(&a.payload).is_some_and(|update| is_hidden_goal_change(update.change))
}

/// A payload's fields; an array, a scalar or nothing has none.
type P<'a> = Option<&'a Map<String, Value>>;

/// The non-empty string at `key`.
fn str_at<'a>(p: P<'a>, key: &str) -> Option<&'a str> {
    p?.get(key)?.as_str().filter(|text| !text.is_empty())
}
/// The number at `key`.
fn number_at(p: P<'_>, key: &str) -> Option<f64> {
    p?.get(key).and_then(json::num)
}
fn non_blank(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !str16::trim(text).is_empty())
}
fn subagent_title(title: Option<&str>) -> Option<String> {
    title.map(|title| clip_text(title, SUBAGENT_TEXT_CHARS))
}
/// A command's text: the payload's, else its data's, as the GUI's row reads it (Grok's rides only in `data`).
fn command_of(p: P<'_>) -> Option<&str> {
    str_at(p, "command").or_else(|| str_at(json::record(p?.get("data")), "command"))
}

/// Label plus detail, as the GUI's row shows them; runtime.error and runtime.warning keep their text in `message`. A warning is
/// labelled with its own message cut short, so then the message alone says it.
fn row_text(a: &ThreadActivityItem, p: P<'_>) -> String {
    let summary = &a.summary;
    if let Some(detail) = str_at(p, "detail") {
        return format!("{summary}: {detail}");
    }
    let Some(message) = str_at(p, "message") else { return summary.clone() };
    let label = summary.strip_suffix("...").or_else(|| summary.strip_suffix('…')).unwrap_or(summary);
    if message.starts_with(label) { message.into() } else { format!("{summary}: {message}") }
}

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
    let mut progress = IndexMap::new();
    if !roster.iter().any(|r| r.kind == RuntimeSubagentKind::Workflow) {
        return GroupedRoster { rows: roster.to_vec(), progress };
    }
    let mut members_of: HashMap<String, Vec<Rc<RuntimeSubagent>>> = HashMap::new();
    for group in derive_agent_panel_model(roster).workflows {
        let members: Vec<_> = group.phases.iter().flat_map(|phase| &phase.members).chain(&group.unphased_members).cloned().collect();
        let mut statuses = IndexMap::new();
        for m in &members {
            *statuses.entry(m.status.as_str().to_owned()).or_insert(0) += 1;
        }
        let phases = group.phases.iter().map(|phase| WorkflowProgressPhase {
            index: phase.index,
            title: clip_text(&phase.title, SUBAGENT_TEXT_CHARS),
            state: phase.state,
            agents: phase.members.len() as i64,
            settled: phase.settled_count,
        });
        let phases = (!group.phases.is_empty()).then(|| phases.collect());
        progress.insert(group.workflow.id.clone(), WorkflowProgress { agents: members.len() as i64, statuses, phases });
        members_of.insert(group.workflow.id.clone(), members);
    }
    let grouped: HashSet<*const RuntimeSubagent> = members_of.values().flatten().map(Rc::as_ptr).collect();
    let mut rows = Vec::with_capacity(roster.len());
    for r in roster.iter().filter(|r| !grouped.contains(&Rc::as_ptr(r))) {
        rows.push(r.clone());
        rows.extend(members_of.get(&r.id).into_iter().flatten().cloned());
    }
    GroupedRoster { rows, progress }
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
    WorkflowFields {
        parent_agent_id: r.parent_agent_id.clone().filter(|id| !id.is_empty()),
        phase_index: r.phase_index,
        attempt: r.attempt.filter(|attempt| *attempt > 1),
        workflow_name: subagent_title(json::non_empty(r.workflow_name.as_deref())),
        workflow: progress.get(&r.id).cloned(),
    }
}

fn roster_view(r: &RuntimeSubagent, progress: &IndexMap<String, WorkflowProgress>) -> RosterRow {
    let WorkflowFields { parent_agent_id, phase_index, attempt, workflow_name, workflow } = workflow_fields(r, progress);
    RosterRow {
        id: r.id.clone(),
        title: subagent_title(Some(&r.title)),
        status: r.status.as_str().into(),
        parent_agent_id,
        phase_index,
        attempt,
        workflow_name,
        workflow,
    }
}

/// The workflow coordinator a task row of a member folds into, in the parent view, as the GUI's spawn row groups a run: its roster
/// row's coordinator, else the id before its slot (`<coordinator>:wf:<n>`). `None` for any other task.
fn workflow_of_task<'a>(task_id: &'a str, roster: &HashMap<&str, &'a RuntimeSubagent>) -> Option<&'a str> {
    let parent = roster.get(task_id).and_then(|row| json::non_empty(row.parent_agent_id.as_deref()));
    if let Some(parent) = parent.filter(|parent| roster.get(parent).is_some_and(|row| row.kind == RuntimeSubagentKind::Workflow)) {
        return Some(parent);
    }
    task_id.find(":wf:").filter(|slot| *slot > 0).map(|slot| &task_id[..slot])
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
    let mut implemented = false;
    for item in items.iter().rev() {
        match item {
            ThreadItem::Message(m) if m.role == ThreadMessageRole::User && is_plan_implementation_message(&m.text) => implemented = true,
            ThreadItem::Activity(a) if a.activity_kind == "turn.proposed.completed" => {
                return Some(ProposedPlan { item: a.clone(), actionable: !implemented });
            }
            _ => {}
        }
    }
    None
}

/// One code point's size inside a JSON string, escaped as `JSON.stringify` escapes it, in UTF-8 bytes. (A `str` holds no lone
/// surrogate, which JSON writes in 6.)
const fn code_point_bytes(c: char) -> i64 {
    match c {
        '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
        '\0'..='\x1f' => 6, // \u00XX
        _ => c.len_utf8() as i64,
    }
}

/// A string's size inside a JSON result (escaped, UTF-8, quotes excluded), counted, never serialised.
fn json_text_bytes(text: &str) -> i64 {
    text.chars().map(code_point_bytes).sum()
}

/// The longest head of `text`, whole code points, whose JSON size is at most `budget` bytes; and that size.
fn head_within(text: &str, budget: i64) -> (&str, i64) {
    let mut bytes = 0;
    for (end, c) in text.char_indices() {
        let cost = code_point_bytes(c);
        if bytes + cost > budget {
            return (&text[..end], bytes);
        }
        bytes += cost;
    }
    (text, bytes)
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
    let mut end = text.len();
    let mut saved = 0;
    for (start, c) in text.char_indices().rev() {
        if saved >= need {
            break;
        }
        saved += code_point_bytes(c);
        end = start;
    }
    CutTail { head: &text[..end], saved }
}

/// "…" (U+2026), which JSON leaves unescaped.
const ELLIPSIS_BYTES: i64 = 3;

/// Suffix sums: `sums[i]` is the total of `values[i…]`, so any tail's total is read in O(1).
fn suffix_sums(values: impl DoubleEndedIterator<Item = i64>) -> Vec<i64> {
    let mut sums = vec![0];
    for value in values.rev() {
        sums.push(sums.last().copied().unwrap_or(0) + value);
    }
    sums.reverse();
    sums
}

fn more(count: usize, noun: &str) -> String {
    format!("…{count} more {noun}{}", if count == 1 { "" } else { "s" })
}

/// A part of the spared row that can be shortened in place.
#[derive(Clone, Copy)]
enum Part {
    Text,
    ToolTitle,
    ToolCommand,
    ToolDetail,
    ToolChangedFiles,
    SubagentTitle,
    Question(usize),
    Files,
    Attachments,
}

/// A text's cut by at least `want` bytes: its head, ending in "…", and what that saved. `None` when nothing.
fn cut_text(value: &str, bytes: i64, want: i64) -> Option<(String, i64)> {
    if bytes <= ELLIPSIS_BYTES {
        return None; // the mark would cost what the cut saves
    }
    let (head, kept) = head_within(value, (bytes - want - ELLIPSIS_BYTES).max(0));
    Some((format!("{head}…"), bytes - kept - ELLIPSIS_BYTES))
}

/// A list's JSON, brackets excluded.
fn list_bytes<T: Serialize>(items: &[T]) -> i64 {
    content_bytes(items.iter().map(|item| result_bytes(item) + 1).sum(), items.len())
}

/// A list's cut: the longest head that, with `marker(from)` for the rest, saves at least `want`; else the marker alone. And what that
/// saved; `None` when nothing.
fn cut_list<T: Serialize + Clone>(items: &[T], bytes: i64, want: i64, marker: impl Fn(usize) -> T) -> Option<(Vec<T>, i64)> {
    let marker_bytes = |from: usize| result_bytes(&marker(from));
    let mut keep = 0;
    let mut head = 0;
    while keep + 1 < items.len() {
        let size = result_bytes(&items[keep]) + 1;
        if head + size + marker_bytes(keep + 1) > bytes - want {
            break;
        }
        head += size;
        keep += 1;
    }
    let saved = bytes - head - marker_bytes(keep);
    (saved > 0).then(|| (items[..keep].iter().cloned().chain([marker(keep)]).collect(), saved))
}

/// `slot` cut as [`cut_text`] does; what it saved.
fn cut_in_place(slot: Option<&mut String>, bytes: i64, want: i64) -> i64 {
    let Some(slot) = slot else { return 0 };
    let Some((text, saved)) = cut_text(slot, bytes, want) else { return 0 };
    *slot = text;
    saved
}

/// One part of `row` cut by at least `want` bytes when it can; what that saved.
fn cut_part(row: &mut TranscriptEntry, part: Part, bytes: i64, want: i64) -> i64 {
    let text = match part {
        Part::Text => row.text.as_mut(),
        Part::ToolTitle => row.tool.as_mut().map(|tool| &mut tool.title),
        Part::ToolCommand => row.tool.as_mut().and_then(|tool| tool.command.as_mut()),
        Part::ToolDetail => row.tool.as_mut().and_then(|tool| tool.detail.as_mut()),
        Part::SubagentTitle => row.subagent.as_mut().and_then(|subagent| subagent.title.as_mut()),
        Part::Question(i) => row.questions.as_mut().and_then(|questions| questions.get_mut(i)),
        Part::ToolChangedFiles => {
            let Some(changed) = row.tool.as_mut().and_then(|tool| tool.changed_files.as_mut()) else { return 0 };
            let Some((kept, saved)) = cut_list(changed, bytes, want, |from| more(changed.len() - from, "file")) else { return 0 };
            *changed = kept;
            return saved;
        }
        Part::Files => {
            let Some(files) = row.files.as_mut() else { return 0 };
            let added = suffix_sums(files.iter().map(|f| f.additions));
            let deleted = suffix_sums(files.iter().map(|f| f.deletions));
            let marker =
                |from: usize| TranscriptFileChange { path: more(files.len() - from, "file"), additions: added[from], deletions: deleted[from] };
            let Some((kept, saved)) = cut_list(files, bytes, want, marker) else { return 0 };
            *files = kept;
            return saved;
        }
        Part::Attachments => {
            let Some(attachments) = row.attachments.as_mut() else { return 0 };
            let marker = |from: usize| TranscriptAttachment { name: more(attachments.len() - from, "attachment"), r#type: "omitted".into() };
            let Some((kept, saved)) = cut_list(attachments, bytes, want, marker) else { return 0 };
            *attachments = kept;
            return saved;
        }
    };
    cut_in_place(text, bytes, want)
}

/// `entry` cut until its JSON is at least `need` bytes smaller, its biggest part first; and what that saved. A text field keeps its
/// head and ends in "…". A list (a checkpoint's files, a tool's changed files, a message's attachments) keeps its head and one last
/// element of its own shape counting the rest (a checkpoint's also carries the rest's line totals), so the row's type holds. `None`
/// when even every part at its minimum would not do: the row's skeleton does not fit.
fn cut_row(entry: &TranscriptEntry, need: i64) -> Option<(TranscriptEntry, i64)> {
    let mut parts: Vec<(i64, Part)> = Vec::new();
    if let Some(text) = &entry.text {
        parts.push((json_text_bytes(text), Part::Text));
    }
    if let Some(tool) = &entry.tool {
        parts.push((json_text_bytes(&tool.title), Part::ToolTitle));
        parts.extend(tool.command.iter().map(|command| (json_text_bytes(command), Part::ToolCommand)));
        parts.extend(tool.detail.iter().map(|detail| (json_text_bytes(detail), Part::ToolDetail)));
        parts.extend(tool.changed_files.iter().filter(|changed| !changed.is_empty()).map(|changed| (list_bytes(changed), Part::ToolChangedFiles)));
    }
    if let Some(title) = entry.subagent.as_ref().and_then(|subagent| json::non_empty(subagent.title.as_deref())) {
        parts.push((json_text_bytes(title), Part::SubagentTitle));
    }
    parts.extend(entry.questions.iter().flatten().enumerate().map(|(i, question)| (json_text_bytes(question), Part::Question(i))));
    parts.extend(entry.files.iter().filter(|files| !files.is_empty()).map(|files| (list_bytes(files), Part::Files)));
    parts.extend(entry.attachments.iter().filter(|list| !list.is_empty()).map(|list| (list_bytes(list), Part::Attachments)));
    parts.sort_by(|a, b| b.0.cmp(&a.0));
    let mut row = entry.clone();
    let mut saved = 0;
    for (bytes, part) in parts {
        if saved >= need {
            break;
        }
        saved += cut_part(&mut row, part, bytes, need - saved);
    }
    (saved >= need).then_some((row, saved))
}

/// The row a shed never drops: the latest turn's final assistant reply, else that turn's last commentary row, else that turn's newest
/// row. Commentary is narration, not the reply, while the turn has one; a turn with none (interrupted, ended on a tool) ends on its
/// last commentary, as the GUI's timeline does. `None` with no row.
fn spared_index(rows: &[SizedRow<'_, TranscriptEntry>]) -> Option<usize> {
    let latest = rows.iter().filter_map(|e| e.row.turn).max();
    let mut commentary = None;
    let mut newest = None;
    for (i, SizedRow { row: e, .. }) in rows.iter().enumerate().rev() {
        if e.turn != latest {
            continue;
        }
        if e.kind == TranscriptEntryKind::Assistant {
            if e.commentary != Some(true) {
                return Some(i);
            }
            commentary = commentary.or(Some(i));
        }
        newest = newest.or(Some(i));
    }
    commentary.or(newest)
}

/// The turns the rows present belong to, first and last; `None` when none belongs to one.
fn covered_of(rows: &[TranscriptEntry]) -> Option<(i64, i64)> {
    let turns = || rows.iter().filter_map(|e| e.turn);
    Some((turns().min()?, turns().max()?))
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
    rows.iter().map(|row| SizedRow { row, bytes: result_bytes(row) + 1 }).collect()
}

/// A list's JSON inside the result, brackets excluded: every row's bytes but the last comma.
const fn content_bytes(sum: i64, count: usize) -> i64 {
    if count > 0 { sum - 1 } else { 0 }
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
    let mut sum: i64 = rows.iter().map(|r| r.bytes).sum();
    let mut count = rows.len();
    let ids: HashSet<&str> = rows.iter().map(|x| x.row.id()).collect();
    let coordinator = |x: &SizedRow<'a, T>| x.row.parent_agent_id().filter(|parent| *parent != x.row.id() && ids.contains(parent));
    let parents: HashSet<&str> = rows.iter().filter_map(coordinator).collect();
    let live = |x: &SizedRow<'a, T>| ACTIVE_SUBAGENT_STATUSES.iter().any(|status| status.as_str() == x.row.status());
    // The tier each row goes in.
    let tier_of = |x: &SizedRow<'a, T>| match (coordinator(x).is_some(), live(x)) {
        (true, false) => 0,
        (false, false) if !parents.contains(x.row.id()) => 1,
        (true, true) => 2,
        (false, false) => 3,
        (false, true) => 4,
    };
    let tiers: Vec<usize> = rows.iter().map(tier_of).collect();
    let mut gone = vec![false; rows.len()];
    'shed: for tier in 0..5 {
        for (i, r) in rows.iter().enumerate().filter(|(i, _)| tiers[*i] == tier) {
            if content_bytes(sum, count) <= allowance {
                break 'shed;
            }
            gone[i] = true;
            sum -= r.bytes;
            count -= 1;
        }
    }
    FittedRoster {
        rows: rows.iter().zip(&gone).filter(|(_, gone)| !**gone).map(|(r, _)| r.row).collect(),
        bytes: content_bytes(sum, count),
        trimmed: count < rows.len(),
    }
}

/// The entries within `allowance` bytes (their JSON, brackets excluded), in one pass, and their exact size: reasoning rows, then tool
/// detail, then whole rows, each oldest first: the oldest turn's rows, then the latest turn's own older ones. The spared row
/// ([`spared_index`]) is never dropped: it is cut last, its biggest part first ([`cut_row`]). Empty only when not even that row's
/// skeleton fits. Pure, and linear: every row was measured once.
fn fit_entries(entries: &[SizedRow<'_, TranscriptEntry>], allowance: i64) -> (Vec<TranscriptEntry>, i64) {
    let mut sum: i64 = entries.iter().map(|r| r.bytes).sum();
    let mut count = entries.len();
    let over = |sum: i64, count: usize| content_bytes(sum, count) > allowance;
    let Some(spared) = spared_index(entries).filter(|_| over(sum, count)) else {
        return (entries.iter().map(|r| r.row.clone()).collect(), content_bytes(sum, count));
    };
    let mut rows: Vec<Option<(Cow<'_, TranscriptEntry>, i64)>> = entries.iter().map(|e| Some((Cow::Borrowed(e.row), e.bytes))).collect();
    // Reasoning rows, oldest first.
    for (i, slot) in rows.iter_mut().enumerate() {
        if !over(sum, count) {
            break;
        }
        if i != spared && let Some((_, bytes)) = slot.take_if(|(row, _)| row.kind == TranscriptEntryKind::Reasoning) {
            sum -= bytes;
            count -= 1;
        }
    }
    // Tool detail, oldest first, down to SHED_DETAIL_CHARS: the size moves by the text's own bytes, never re-measured.
    for (row, bytes) in rows.iter_mut().flatten() {
        if !over(sum, count) {
            break;
        }
        let Some(detail) = row.tool.as_ref().and_then(|tool| tool.detail.as_deref()) else { continue };
        let kept = clip_text(detail, SHED_DETAIL_CHARS);
        if kept == detail {
            continue;
        }
        let saved = json_text_bytes(detail) - json_text_bytes(&kept);
        if let Some(tool) = &mut row.to_mut().tool {
            tool.detail = Some(kept);
        }
        *bytes -= saved;
        sum -= saved;
    }
    // Whole rows, oldest first; then, alone, the spared row is cut.
    for (i, slot) in rows.iter_mut().enumerate() {
        if !over(sum, count) {
            break;
        }
        if i != spared && let Some((_, bytes)) = slot.take() {
            sum -= bytes;
            count -= 1;
        }
    }
    if over(sum, count) && let Some((row, bytes)) = &mut rows[spared] {
        let Some((cut, saved)) = cut_row(row, content_bytes(sum, count) - allowance) else { return (Vec::new(), 0) };
        *row = Cow::Owned(cut);
        *bytes -= saved;
        sum -= saved;
    }
    (rows.into_iter().flatten().map(|(row, _)| row.into_owned()).collect(), content_bytes(sum, count))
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
    let end = before_turn.unwrap_or(turn_count.saturating_add(1)).saturating_sub(1).min(turn_count).max(0);
    TranscriptRange { start: end.saturating_sub(turns.max(1)).saturating_add(1).max(1), end }
}

/// The owner an older log's UNSTAMPED output chunk takes. Claude wrote a subagent's command and file-change output with no agent id
/// while every other row of the call carried one (fixture claude/07); the adapter stamps the chunk now, but a log keeps what a host
/// from before that wrote, and an older host surviving a deploy writes such chunks until its drain-restart. As it stands, such a chunk
/// reads as the parent's. It takes the owner of its call's lifecycle rows ([`TOOL_KINDS`] of the same `toolUseId` with a non-blank
/// `agentId`) in the same snapshot, as the GUI's drill-in reads it. `None` for any other item, and for a chunk whose call has no owned
/// row there. The owners are read once per read, at the first unstamped chunk, and the parent's own command output is unstamped too,
/// so that is nearly every read: one more pass over the snapshot.
fn unstamped_chunk_owner<'a>(items: &'a [ThreadItem]) -> impl Fn(&ThreadItem) -> Option<&'a str> {
    let owners: OnceCell<HashMap<&'a str, &'a str>> = OnceCell::new();
    move |item| {
        let chunk = item.as_activity().filter(|a| a.activity_kind == "tool.output" && !is_agent_owned_activity(a))?;
        let call_id = str_at(chunk.payload.as_object(), "toolUseId")?;
        let owners = owners.get_or_init(|| {
            let mut owners = HashMap::new();
            for row in items.iter().filter_map(ThreadItem::as_activity).filter(|row| TOOL_KINDS.contains(&row.activity_kind.as_str())) {
                let p = row.payload.as_object();
                let owner = non_blank(row.agent_id.as_deref()).or_else(|| non_blank(str_at(p, "agentId")));
                if let (Some(call), Some(owner)) = (str_at(p, "toolUseId"), owner) {
                    owners.insert(call, owner);
                }
            }
            owners
        });
        owners.get(call_id).copied()
    }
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
    // 1. Turn numbering: the ordinal among STARTED turns, the same number revert_session and get_turn_diff speak in; the highest is
    //    turn_count.
    let ordered = started_turns(&snap.turns);
    let turn_count = ordered.len() as i64;
    // 2. The range read, [start, end]; the turns before it are the caller's to page back to (`older_turns`, below).
    let range = transcript_range(turn_count, opts.turns, opts.before_turn);
    let agent_id = json::non_empty(opts.agent_id);
    let grouped = grouped_roster(&snap.roster);
    let entries = build_entries(snap, &opts, &ordered, range, &grouped.progress);
    let agents: Vec<RosterRow> = match agent_id {
        Some(_) => Vec::new(),
        None => grouped.rows.iter().map(|r| roster_view(r, &grouped.progress)).collect(),
    };
    // One shape for the result and for its frame, so what is measured is what is returned.
    let shaped = |list: Vec<TranscriptEntry>, subagents: Vec<RosterRow>, covered, older_turns: i64, truncated: bool, subagents_truncated: bool| TranscriptResult {
        entries: list,
        turn_count,
        older_turns,
        covered_turns: covered,
        unavailable_turns: opts.unavailable.map(|unavailable| unavailable.turns),
        truncated,
        subagents,
        subagents_truncated: subagents_truncated.then_some(true),
    };
    // `older_turns` counts back from the first turn delivered. A shed drops whole rows oldest first, so once it has dropped any, the
    // range's first turns may have none left: counting from `start` would page past them, and the caller would never be shown them.
    // From `covered_turns.0` the next read takes them in.
    let whole_count = entries.len();
    let result = |list: Vec<TranscriptEntry>, subagents: Vec<RosterRow>, truncated: bool, subagents_truncated: bool| {
        let covered = covered_of(&list);
        let first = covered.filter(|_| list.len() < whole_count).map_or(range.start, |(first, _)| first);
        shaped(list, subagents, covered, first - 1, truncated, subagents_truncated)
    };
    // The frame is the result with both lists empty. A result whose frame, entries (E) and subagent list (R) fit max_chars comes back
    // whole: nothing shed, no flags, and so no hint, but for the sentence about unavailable turns, whose field it must leave room for.
    // Only a shed one keeps TRANSCRIPT_HINT_BYTES free, plus that sentence and the space the caller joins the two with.
    let frame = |covered: Option<(i64, i64)>, older_turns: i64, truncated: bool, subagents_truncated: bool| {
        result_bytes(&shaped(Vec::new(), Vec::new(), covered, older_turns, truncated, subagents_truncated))
    };
    let said = opts.unavailable.map(|unavailable| json_text_bytes(&unavailable.hint));
    let budget = opts.max_chars - TRANSCRIPT_HINT_BYTES - said.map_or(0, |said| said + 1);
    let sized_entries = sized(&entries);
    let sized_agents = sized(&agents);
    let entry_bytes = content_bytes(sized_entries.iter().map(|r| r.bytes).sum(), sized_entries.len());
    let agent_bytes = content_bytes(sized_agents.iter().map(|a| a.bytes).sum(), sized_agents.len());
    let whole_hint = said.map_or(0, |said| HINT_FIELD_BYTES + said);
    if frame(covered_of(&entries), range.start - 1, false, false) + entry_bytes + agent_bytes + whole_hint <= opts.max_chars {
        return result(entries, agents, false, false);
    }
    // Over it (§7.6 and its fix-round rulings), in the widest frame (`covered_turns` and `older_turns` at their most digits, as neither
    // is known before the shed): the subagent list takes what the entries do not need and never less than ROSTER_SHARE of the room when
    // it needs it; the entries get exactly what it leaves.
    let widest = (turn_count > 0).then_some((turn_count, turn_count));
    let room = budget - frame(widest, turn_count, true, true);
    let mut listed = fit_roster(&sized_agents, ((room as f64 * ROSTER_SHARE).floor() as i64).max(room - entry_bytes));
    let (fitted, fitted_bytes) = fit_entries(&sized_entries, budget - frame(widest, turn_count, true, listed.trimmed) - listed.bytes);
    // What the entries leave unused goes back to the roster: one more pass over that room. It can only re-add rows, the last dropped
    // first (live ones, newest first), since the entries never used more than the first pass left. The first pass's `room − E` term is
    // kept as ruled but has been redundant since this pass: on a shed result it always trims the roster, so this pass still runs and
    // finds the same rows. It spares nothing.
    if listed.trimmed {
        listed = fit_roster(&sized_agents, room - fitted_bytes);
    }
    let trimmed = listed.trimmed;
    result(fitted, listed.rows.into_iter().cloned().collect(), true, trimmed)
}

/// What the view's lifecycle rows say of a call, in any turn.
#[derive(Clone, Copy, Default)]
struct CallFacts<'a> {
    title: Option<&'a str>,
    command: Option<&'a str>,
    ended: Option<&'a str>,
}

/// The rows of the range, whole and in time order.
fn build_entries(
    snap: &ThreadSnapshotPayload,
    opts: &TranscriptOptions<'_>,
    ordered: &[StartedTurn<'_>],
    TranscriptRange { start, end }: TranscriptRange,
    progress: &IndexMap<String, WorkflowProgress>,
) -> Vec<TranscriptEntry> {
    let agent_id = json::non_empty(opts.agent_id);
    let include = |what: TranscriptInclude| opts.include.contains(&what);
    let turn_index: HashMap<&str, i64> = ordered.iter().zip(1..).map(|(t, ordinal)| (t.turn_id, ordinal)).collect();
    let turn_id_of = item_turn_id(ordered);
    let roster: HashMap<&str, &RuntimeSubagent> = snap.roster.iter().map(|r| (r.id.as_str(), &**r)).collect();
    let actionable_plan = proposed_plan(opts.window_items.unwrap_or(&snap.items)).filter(|plan| plan.actionable).map(|plan| plan.item);
    // An old Claude log's re-emitted opening paragraphs (`re_emitted_assistant_copies`) are no row of the parent view, as the GUI's
    // timeline leaves them out; counted over every item this read holds, the window and any older page merged under it. A drill-in
    // shows its agent's messages as they are, as the GUI's does.
    let repaired = agent_id.is_none() && repairs_re_emitted_assistant_copies(Some(snap.head.adapter.as_str()));
    let copies = if repaired { re_emitted_assistant_copies(&snap.items, None) } else { IndexSet::new() };
    let in_range = |ordinal: i64| (start..=end).contains(&ordinal);
    let selected = |id: &str| turn_index.get(id).is_some_and(|ordinal| in_range(*ordinal));
    // A row with no turn (a turn the host never started: its message, its failure) belongs to the range by its time: from the range's
    // first turn on (from the very start when that is turn 1), and before the turn after the range.
    let requested_at = |ordinal: i64| ordered.get(ordinal as usize - 1).map(|t| t.requested_at.as_str());
    let earliest = if start > 1 { requested_at(start) } else { None }.unwrap_or("");
    let beyond = requested_at(end + 1);
    // An AGENT's task row anchors it in the parent view even when it carries an agent id (Codex, OpenCode and Grok stamp the task's own
    // id on it); a stamped background shell's row stays out, as in the GUI.
    let is_agent_anchor = |item: &ThreadItem| {
        item.as_activity().is_some_and(|a| a.activity_kind.starts_with("task.") && json::get_str(&a.payload, &["agentKind"]) == Some("agent"))
    };
    // A row's owner: its own stamp, else (an older log's unstamped output chunk) its call's.
    let inherited_owner = unstamped_chunk_owner(&snap.items);
    let owner_of = |item: &'_ ThreadItem| -> Option<String> {
        json::non_empty(item.agent_id()).or_else(|| inherited_owner(item)).map(str::to_owned)
    };
    let in_scope = |item: &ThreadItem| match (agent_id, json::non_empty(item.agent_id()).or_else(|| inherited_owner(item))) {
        (Some(agent_id), owner) => owner == Some(agent_id),
        (None, owner) => owner.is_none() || is_agent_anchor(item),
    };
    // A call whose rows in the view are all turnless, ownerless and unclosed is no entry, as the GUI's timeline shows it none. The
    // Claude normaliser writes no such rows any more (a woken parent's first message is held for the turn that opens, and the tail of a
    // message whose turn ended rides that message's turn), but a log written before 2026-09-28 holds them: a parent call that started
    // while no turn was open (the tail of an interrupted message; before the hold, every woken call) sent its start and any early input
    // update turnless, and the next turn to open adopted it with one update on that turn. A rewind of that turn removes it with the
    // rest, leaving the turnless rows as all there is of the call, which the GUI hides (the start as superseded; an update still in
    // progress as a neutral row): no running call, and a host's first load writes it no closer either. The calls a row of the view
    // anchors, by its turn, its owner, or as the call's close (`anchors_call`, the one rule):
    let mut anchored_calls: HashSet<&str> = HashSet::new();
    for item in &snap.items {
        let Some(a) = item.as_activity().filter(|a| CALL_ROW_KINDS.contains(&a.activity_kind.as_str())) else { continue };
        if in_scope(item) && anchors_call(a) {
            anchored_calls.insert(str_at(a.payload.as_object(), "toolUseId").unwrap_or(&a.id));
        }
    }
    let in_turns = |item: &ThreadItem, turn_id: Option<&str>| match json::non_empty(turn_id) {
        Some(id) => selected(id),
        None => item.created_at() >= earliest && beyond.is_none_or(|beyond| item.created_at() < beyond),
    };
    let mut entries: Vec<TranscriptEntry> = Vec::new();
    // Where each call's, request's and task's one entry is.
    let mut tools: HashMap<&str, usize> = HashMap::new();
    let mut requests: HashMap<(char, &str), usize> = HashMap::new();
    let mut tasks: IndexMap<&str, usize> = IndexMap::new();
    // A command's streamed output: the calls in the view that streamed some (`tool.output` rows of `command_output`, never a file
    // change's `file_change_output`), each one's latest chunk in the range, and its latest lifecycle row there that says it is a
    // command. What the view's lifecycle rows say of a call, in any turn, is kept for an entry built from a chunk alone (below).
    let mut streamed: IndexSet<&str> = IndexSet::new();
    let mut latest_chunk: HashMap<&str, &ThreadItem> = HashMap::new();
    let mut latest_command_row: HashMap<&str, &str> = HashMap::new();
    let mut call_facts: HashMap<&str, CallFacts<'_>> = HashMap::new();
    // An anchor names its agent in `subagent.id`; it carries no owner stamp.
    let base = |item: &ThreadItem, turn_id: Option<&str>, kind: TranscriptEntryKind| {
        let turn = json::non_empty(turn_id).and_then(|id| turn_index.get(id).copied());
        let agent_id = if kind == TranscriptEntryKind::Subagent { None } else { owner_of(item) };
        TranscriptEntry { agent_id, ..TranscriptEntry::new(turn, turn_id.map(str::to_owned), kind, item.created_at()) }
    };
    for item in &snap.items {
        if !in_scope(item) {
            continue;
        }
        let turn_id = turn_id_of(item);
        let ranged = in_turns(item, turn_id);
        if let ThreadItem::Activity(a) = item {
            let kind = a.activity_kind.as_str();
            let p = a.payload.as_object();
            let call_id = str_at(p, "toolUseId");
            // A chunk of a command's streamed output is never a row, but it says the call has output only the host can join whole.
            // Counted wherever it falls in the view, not only in the range: a background shell outlives the turn that launched it, and
            // its chunks carry whichever turn is live when they arrive.
            if kind == "tool.output" {
                if let Some(call_id) = call_id.filter(|_| str_at(p, "streamKind") == Some("command_output")) {
                    streamed.insert(call_id);
                    if ranged {
                        latest_chunk.insert(call_id, item);
                    }
                }
                continue;
            }
            if let Some(call_id) = call_id.filter(|_| TOOL_KINDS.contains(&kind)) {
                let facts = call_facts.entry(call_id).or_default();
                facts.title = str_at(p, "title").or(facts.title);
                facts.command = command_of(p).or(facts.command);
                match kind {
                    "tool.completed" => facts.ended = Some(str_at(p, "status").unwrap_or("completed")),
                    "tool.denied" => facts.ended = Some("declined"),
                    _ => {}
                }
            }
        }
        if !ranged {
            continue;
        }
        let base = |kind| base(item, turn_id, kind);
        let a = match item {
            ThreadItem::Message(m) => {
                if m.role == ThreadMessageRole::Reasoning && !include(TranscriptInclude::Reasoning) || copies.contains(&m.id) {
                    continue;
                }
                let mut e = base(match m.role {
                    ThreadMessageRole::User => TranscriptEntryKind::User,
                    ThreadMessageRole::Assistant => TranscriptEntryKind::Assistant,
                    _ => TranscriptEntryKind::Reasoning,
                });
                e.text = Some(m.text.clone());
                if m.role == ThreadMessageRole::Assistant && m.message_kind == Some(ThreadMessageKind::Commentary) {
                    e.commentary = Some(true);
                }
                let view = |a: &AttachmentRef| TranscriptAttachment { name: a.name().into(), r#type: a.attachment_type().into() };
                e.attachments = m.attachments.as_ref().filter(|list| !list.is_empty()).map(|list| list.iter().map(view).collect());
                entries.push(e);
                continue;
            }
            ThreadItem::Activity(a) => a,
        };
        let kind = a.activity_kind.as_str();
        let p = a.payload.as_object();
        if SKIPPED_ACTIVITY.contains(&kind) || is_hidden_goal_row(a) {
            continue;
        }
        if TOOL_KINDS.contains(&kind) {
            if !include(TranscriptInclude::Tools) {
                continue;
            }
            let key = str_at(p, "toolUseId").unwrap_or(&a.id);
            if !anchored_calls.contains(key) {
                continue;
            }
            let at = *tools.entry(key).or_insert_with(|| {
                let mut e = base(TranscriptEntryKind::Tool);
                e.tool = Some(TranscriptTool {
                    r#type: str_at(p, "itemType").unwrap_or("tool").into(),
                    title: str_at(p, "title").unwrap_or(&a.summary).into(),
                    status: str_at(p, "status").unwrap_or("inProgress").into(),
                    ..Default::default()
                });
                entries.push(e);
                entries.len() - 1
            });
            let e = &mut entries[at];
            let t = e.tool.get_or_insert_default();
            if let Some(item_type) = str_at(p, "itemType") {
                t.r#type = item_type.into();
            }
            if let Some(title) = str_at(p, "title") {
                t.title = title.into();
            }
            if let Some(status) = str_at(p, "status") {
                t.status = status.into();
            }
            if kind == "tool.denied" {
                t.status = "declined".into();
            }
            if let Some(command) = command_of(p) {
                t.set_command(command);
            }
            let is_command = str_at(p, "itemType") == Some("command_execution");
            // A command's detail is what the GUI's row shows (`command_display_detail`): the provider's, or the output its data carries
            // where that detail is empty, repeats the title or only echoes the command. An activity that gives none (an echo with no
            // output yet) leaves the detail an earlier one gave, as the GUI's row keeps it. Never the start's: the GUI shows a start only
            // while no other lifecycle row of its call is in its input (the next one replaces it whole), while here a detail outlives a
            // later row that gives none; and Grok's first frame carries no ACP `kind`, so its echo of the command would read as a detail
            // and outlive a completion with no output.
            let detail = match (is_command, kind) {
                (false, _) => str_at(p, "detail").map(str::to_owned),
                (true, "tool.started") => None,
                (true, _) => command_display_detail(&a.payload, None),
            };
            if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
                t.set_detail(detail);
            }
            if let Some(changed) = p.and_then(|p| p.get("changedFiles")).and_then(Value::as_array) {
                t.set_changed_files(changed.iter().filter_map(Value::as_str).map(str::to_owned).collect());
            }
            // Where the whole of what the read cut lives (`truncated`, the slimmer's promise, §5.6): the latest cut row of those the host
            // stores whole: the completion or a denial, the row the GUI's "Load full output" reads. Never the start, where the read cut
            // the call's input and no output, nor an update: ingestion stores a `tool.updated` already cut, so its item holds nothing its
            // row does not (the GUI's item read on a running call that streamed nothing reads that same preview back; one that streamed
            // reads the call's join, GUI spec §6.3). The denial half is forward-compatible: a denial carries no `data` today and is never
            // cut on the wire, so it names no id until one carries more than the read can show.
            if p.and_then(|p| p.get("truncated")) == Some(&Value::Bool(true)) && matches!(kind, "tool.completed" | "tool.denied") {
                e.output_item_id = Some(a.id.clone());
            }
            if str_at(p, "toolUseId").is_some() && is_command {
                latest_command_row.insert(key, &a.id);
            }
            continue;
        }
        if kind.starts_with("task.") {
            if agent_id.is_some() {
                continue; // anchors live in the parent view only
            }
            let task_id = str_at(p, "taskId").unwrap_or(&a.id);
            // A workflow member's rows fold into its coordinator's one anchor, as the GUI's spawn row shows a run: the coordinator's
            // roster row (below) says how its members stand, and the roster lists them.
            let run = workflow_of_task(task_id, &roster);
            let at = *tasks.entry(run.unwrap_or(task_id)).or_insert_with(|| {
                let mut e = base(TranscriptEntryKind::Subagent);
                e.subagent = Some(match run {
                    Some(run) => RosterRow { id: run.into(), title: None, status: "running".into(), ..Default::default() },
                    None => RosterRow {
                        id: task_id.into(),
                        title: subagent_title(str_at(p, "title").or_else(|| str_at(p, "description"))),
                        status: str_at(p, "status").unwrap_or("running").into(),
                        ..Default::default()
                    },
                });
                entries.push(e);
                entries.len() - 1
            });
            if run.is_some() {
                continue;
            }
            let subagent = entries[at].subagent.get_or_insert_default();
            if let Some(title) = str_at(p, "title") {
                subagent.title = subagent_title(Some(title));
            }
            if kind == "task.completed" {
                let status = str_at(p, "status").unwrap_or("completed");
                subagent.status = if status == "stopped" { "interrupted" } else { status }.into();
            }
            continue;
        }
        if matches!(kind, "approval.requested" | "approval.resolved") {
            if !include(TranscriptInclude::Activity) {
                continue;
            }
            let request_id = str_at(p, "requestId").unwrap_or(&a.id);
            let at = *requests.entry(('a', request_id)).or_insert_with(|| {
                entries.push(TranscriptEntry { request_id: Some(request_id.into()), ..base(TranscriptEntryKind::Approval) });
                entries.len() - 1
            });
            let e = &mut entries[at];
            if let Some(request_kind) = str_at(p, "requestKind") {
                e.request_kind = Some(request_kind.into());
            }
            if let Some(detail) = str_at(p, "detail") {
                e.text = Some(cap_text(detail, 2000).text.into());
            }
            if kind == "approval.resolved" {
                e.decision = Some(str_at(p, "decision").unwrap_or("resolved").into());
            }
            continue;
        }
        if matches!(kind, "user-input.requested" | "user-input.resolved") {
            if !include(TranscriptInclude::Activity) {
                continue;
            }
            let request_id = str_at(p, "requestId").unwrap_or(&a.id);
            let at = *requests.entry(('q', request_id)).or_insert_with(|| {
                entries.push(TranscriptEntry { request_id: Some(request_id.into()), answered: Some(false), ..base(TranscriptEntryKind::Question) });
                entries.len() - 1
            });
            let e = &mut entries[at];
            if let Some(questions) = p.and_then(|p| p.get("questions")).and_then(Value::as_array) {
                let text = |q: &Value| str_at(q.as_object(), "question").or_else(|| str_at(q.as_object(), "header")).map(str::to_owned);
                e.questions = Some(questions.iter().filter_map(text).collect());
            }
            if kind == "user-input.resolved" {
                e.answered = Some(true);
            }
            continue;
        }
        if kind == "turn.proposed.completed" {
            let mut e = base(TranscriptEntryKind::Plan);
            e.text = Some(str_at(p, "planMarkdown").unwrap_or("").into());
            e.actionable = Some(actionable_plan.as_ref().is_some_and(|plan| plan.id == a.id));
            entries.push(e);
            continue;
        }
        // A compaction marker in the GUI's reading: a `context-compaction` row or an old log's `thread.state.changed {state:
        // "compacted"}`, in the state the GUI shows; an unreadable one is settled. A subagent compacting its own context (an agent id on
        // the row or on its payload) is not the conversation's: the parent view leaves it out, as the GUI's timeline does.
        if is_compaction_activity(a) {
            if !include(TranscriptInclude::Activity) || (agent_id.is_none() && is_agent_owned_activity(a)) {
                continue;
            }
            let mut e = base(TranscriptEntryKind::Compaction);
            e.state = Some(compaction_marker_state(a).as_str().into());
            e.before_tokens = number_at(p, "beforeTokens");
            e.after_tokens = number_at(p, "afterTokens");
            entries.push(e);
            continue;
        }
        if !include(TranscriptInclude::Activity) || (kind == "hook.completed" && str_at(p, "outcome") == Some("success")) {
            continue;
        }
        // A hook that failed is an error row (its tone), one cancelled, or ending any other way, a warning row.
        let (row_kind, text) = if a.tone == ThreadActivityTone::Error {
            (TranscriptEntryKind::Error, row_text(a, p))
        } else if matches!(kind, "runtime.warning" | "hook.completed") {
            (TranscriptEntryKind::Warning, row_text(a, p))
        } else if INFO_ACTIVITY.contains(&kind) {
            (TranscriptEntryKind::Info, a.summary.clone())
        } else {
            continue;
        };
        entries.push(TranscriptEntry { text: Some(text), ..base(row_kind) });
    }
    // A command whose output was streamed (a background shell's, a running command's so far) has it in no item's data: the host joins
    // the chunks (`GET …/items/:itemId/output`), and read_tool_output resolves the call from any of its command rows, or from one of its
    // chunks.
    for call_id in streamed {
        let chunk = latest_chunk.get(call_id).copied();
        if let Some(&at) = tools.get(call_id) {
            // Where no cut completion already names the call: its latest command row in the range, else its latest chunk.
            let row_id = latest_command_row.get(call_id).copied().or_else(|| chunk.map(ThreadItem::id));
            let e = &mut entries[at];
            if e.output_item_id.is_none() {
                e.output_item_id = row_id.map(str::to_owned);
            }
            continue;
        }
        // No row of the call in the range: an entry of its own, built from its latest chunk there. Retention keeps a running call's
        // opening row, within a cap (`OPEN_WORK_RETENTION_LIMIT`), so this is mostly a call whose rows lie in other turns of the view (a
        // background shell outlives the turn that launched it) or one whose opening row is past the cap. In a drill-in only: a Claude
        // subagent's chunks carry its id now, but a log a host wrote before that stamp holds unstamped ones (fixture claude/07), and once
        // such a call's rows are gone no owner can be read for its chunk; the parent's scope can hold a subagent's output, which is no
        // parent entry. A parent call's entry rides its opening row.
        let (Some(agent_id), Some(item), true) = (agent_id, chunk, include(TranscriptInclude::Tools)) else { continue };
        let ThreadItem::Activity(chunk) = item else { continue };
        let facts = call_facts.get(call_id).copied().unwrap_or_default();
        // Its title: its rows' in the view; else, for a background task (one command) its roster row's (the shell's description, or the
        // command itself; never the task's own id, the roster's fallback when nothing named it); else its command; else the chunk's own
        // ("Tool output"). An agent's roster row names none of the calls it runs.
        let task = roster.get(agent_id).filter(|task| task.agent_kind == RuntimeSubagentAgentKind::Background);
        let roster_title = task.and_then(|task| non_blank(Some(&task.title)).map(str16::trim).filter(|title| *title != task.id));
        let title = facts.title.map(str::to_owned).or_else(|| subagent_title(roster_title)).or_else(|| facts.command.map(str::to_owned));
        let mut entry = base(item, turn_id_of(item), TranscriptEntryKind::Tool);
        entry.tool = Some(TranscriptTool {
            r#type: "command_execution".into(),
            title: title.unwrap_or_else(|| chunk.summary.clone()),
            status: facts.ended.unwrap_or("inProgress").into(),
            command: facts.command.map(str::to_owned),
            ..Default::default()
        });
        entry.output_item_id = Some(chunk.id.clone());
        entries.push(entry);
    }
    // The roster folds these same rows (a resume reopens, "stopped" is "interrupted", a dead session interrupts) and is what the GUI
    // resolves a spawn row from, so it wins whenever it has the task.
    for (id, at) in tasks {
        if let Some(row) = roster.get(id) {
            entries[at].subagent = Some(roster_view(row, progress));
        }
    }
    // Per-turn file changes from the checkpoints (§7.6 "changes").
    if agent_id.is_none() {
        for cp in snap.checkpoints.iter().filter(|cp| !cp.files.is_empty()) {
            let Some(turn_id) = json::non_empty(cp.turn_id.as_deref()).filter(|id| selected(id)) else { continue };
            let turn = turn_index.get(turn_id).copied();
            let mut e = TranscriptEntry::new(turn, Some(turn_id.into()), TranscriptEntryKind::Changes, &*cp.completed_at);
            let file = |f: &CheckpointFile| TranscriptFileChange { path: f.path.clone(), additions: f.additions, deletions: f.deletions };
            e.files = Some(cp.files.iter().map(file).collect());
            entries.push(e);
        }
    }
    entries.sort_by(|x, y| str16::compare(&x.created_at, &y.created_at));
    entries
}

#[cfg(test)]
#[path = "transcript_test.rs"]
mod transcript_test;
