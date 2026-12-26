//! Port of apps/daemon/src/agent-host/adapters/claude/normalize.ts
//!
//! Claude adapter: the SDK message demux (spec §4.2, §4.5 Claude).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeAdapter.ts` (`handleSdkMessage`, `handleStreamEvent`,
//! `handleUserMessage`, `handleAssistantMessage`, `handleResultMessage`, `handleSystemMessage`, `handleSdkTelemetryMessage`,
//! `completeTurn`).
//!
//! This module is the whole replay surface: every committed fixture is fed through [`ClaudeNormalizer::handle_message`] and the emitted
//! `RuntimeEvent` sequence is asserted. Nothing here touches a process, a socket or the clock beyond the injected [`Clock`].
//!
//! **An unmapped provider message is surfaced, never dropped** (§10): the top-level match and the `system` subtype match each end in a
//! `runtime.warning`, which never ends an active turn.
//!
//! The class is one struct with its methods split by concern (TS line ranges in each file's header): `events` (the envelope and the rows
//! the session asks for), `turns`, `demux` (`handle_message`, compaction, `system`), `stream`, `conversation` (`user`, `assistant`,
//! `result`), `outcome` (how a `result` ended), `tasks`, `workflows`, `nested`, `step_list`, `usage` (rate limits, tokens), `goals`.
//! Its state is in `state` and in the fields below.
//!
//! Every method takes `&self` over cells, and no borrow is held while a [`NormalizerOptions`] callback, the clock or the id generator runs:
//! the session's callbacks read the normaliser back.
mod conversation;
mod demux;
mod events;
mod goals;
mod nested;
mod outcome;
mod state;
mod step_list;
mod stream;
mod tasks;
mod turns;
mod usage;
mod workflows;

use super::cursor::ClaudeTurnBoundary;
use claude_sdk::SDKMessage;
use indexmap::{IndexMap, IndexSet};
use orq_adapter_claude_1::agent_host::adapters::claude::classify::trimmed_string;
use orq_adapter_claude_1::agent_host::adapters::claude::usage::{ClaudeScopedLimitNames, ClaudeTokenUsageSnapshot};
use orq_adapter_claude_2::agent_host::adapters::claude::goal::{ClaudeGoalTracker, ClaudeGoalTrackerOptions};
use orq_agent_host_boxes_1::agent_host::adapter::{Clock, IdGen};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentGoal, ProviderThreadTurnSnapshot, RuntimeSessionState};
use rt::json::{self, Value};
use state::{
    PendingCompaction, PreTurnStream, PromptCacheRequest, RateLimitState, StepListEntry, StreamedBlock, TaskAgentState, ToolInFlight,
    WorkflowRunState,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub use events::{ClaudeProposedPlan, ClaudeRequestOpened, ClaudeRequestResolved, ClaudeUserInputRequested, ClaudeUserInputResolved};
pub use goals::GoalTranscriptRead;
pub use outcome::ClaudeFailure;
pub use state::ClaudeTurnState;
pub use turns::ClaudeTurnStart;

/// What a [`ClaudeNormalizer`] is given. The callbacks are called synchronously, from inside the method that caused them, with no borrow of
/// the normaliser held.
#[derive(Clone)]
pub struct NormalizerOptions {
    pub thread_id: String,
    pub clock: Rc<dyn Clock>,
    pub ids: Rc<dyn IdGen>,
    /// Called with every raw SDK frame, for `raw.ndjson` (§3.1).
    pub on_raw_frame: Option<Rc<dyn Fn(&Value)>>,
    /// Called when a `rate_limit_event` arrives without a percentage, which on this CLI is every one of them: the snapshot's cached windows
    /// are stale and only a fresh `get_usage` can refresh them (§4.1).
    pub on_usage_limits_stale: Option<Rc<dyn Fn()>>,
    /// Called whenever the set of live task ids changes (§3.1 background liveness), with a copy of it.
    pub on_live_tasks_changed: Option<Rc<dyn Fn(&IndexSet<String>)>>,
    /// Called when a background shell starts writing to a file the session should tail, and again when that tail must stop. The normaliser
    /// never touches the filesystem: it reads the path out of the CLI's own tool_result text and hands it over (§4.5 "background shells").
    pub on_background_shell: Option<Rc<dyn Fn(BackgroundShellChange)>>,
    /// Called when a workflow agent's transcript file becomes known, so the session can tail it into
    /// [`ClaudeNormalizer::workflow_agent_records`], and when a run is over. The CLI never forwards a workflow agent's conversation on
    /// stdout; the file is the only place it is (fixture 17).
    pub on_workflow_agent: Option<Rc<dyn Fn(WorkflowAgentChange)>>,
    /// The goal the host's fold holds when this session starts (goals §5.3): the tracker is seeded from it, so a provider repeating it is
    /// no news (§6).
    pub known_goal: Option<AgentGoal>,
    /// A goal was set, replaced or restored: rows the transcript already holds belong to an earlier run, so the session moves its read
    /// position to the end (goals §6.1.4, "start at the set point").
    pub on_goal_set_point: Option<Rc<dyn Fn()>>,
    /// `active_goal: null`: the goal is gone, and only the transcript says whether it was met, impossible or cleared (goals §6.1.6). The
    /// normaliser never touches the filesystem; the session reads it.
    pub on_goal_transcript_check: Option<Rc<dyn Fn()>>,
    /// A `progress` update was throttled (goals §6): the session flushes it with [`ClaudeNormalizer::flush_goal_progress`] at the given
    /// time (epoch ms).
    pub on_goal_progress_deferred: Option<Rc<dyn Fn(i64)>>,
}

impl NormalizerOptions {
    /// The required fields, every optional one absent.
    pub fn new(thread_id: impl Into<String>, clock: Rc<dyn Clock>, ids: Rc<dyn IdGen>) -> Self {
        Self {
            thread_id: thread_id.into(),
            clock,
            ids,
            on_raw_frame: None,
            on_usage_limits_stale: None,
            on_live_tasks_changed: None,
            on_background_shell: None,
            on_workflow_agent: None,
            known_goal: None,
            on_goal_set_point: None,
            on_goal_transcript_check: None,
            on_goal_progress_deferred: None,
        }
    }
}

/// What [`NormalizerOptions::on_workflow_agent`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowAgentChange {
    Tail {
        coordinator_task_id: String,
        member_task_id: String,
        /// The attempt's transcript: `<transcriptDir>/agent-<agentId>.jsonl`.
        transcript_path: String,
    },
    /// One member settled: its transcripts were read up and need no more polls.
    Untail { coordinator_task_id: String, member_task_id: String },
    Stop { coordinator_task_id: String },
}

/// What [`NormalizerOptions::on_background_shell`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackgroundShellChange {
    Tail { task_id: String, output_file: String },
    Stop { task_id: String },
}

/// The item id a background shell's rows carry. Deliberately namespaced: it is synthesised by this adapter, not a provider id, and it must
/// never collide with a `toolu_*` block id.
pub fn background_shell_item_id(task_id: &str) -> String {
    format!("bgshell:{task_id}")
}

/// The code of `Background command "…" completed (exit code 2)`, the only exit code the CLI reports; `None` for a summary without one, or
/// that is no string.
pub fn parse_background_shell_exit_code(summary: Option<&Value>) -> Option<i64> {
    let found = rt::re!(r"\(exit code\s+(-?\d+)\)").exec(summary?.as_str()?)?;
    let code = rt::num::parse_int(found.get(1).unwrap_or(""), 10);
    code.is_finite().then_some(code as i64)
}

/// `ExitPlanMode`'s input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExitPlanModePlan {
    pub plan_markdown: String,
    /// The handle for the plan the CLI actually saved (fixtures README observation 10).
    pub plan_file_path: Option<String>,
}

/// Read `ExitPlanMode`'s input; `None` when it holds no plan.
pub fn extract_exit_plan_mode_plan(value: Option<&Value>) -> Option<ExitPlanModePlan> {
    let record = json::record(value)?;
    Some(ExitPlanModePlan {
        plan_markdown: trimmed_string(record.get("plan"))?,
        plan_file_path: trimmed_string(record.get("planFilePath")),
    })
}

/// One session's normaliser. No event it returns was emitted yet: the caller emits them, in order.
pub struct ClaudeNormalizer {
    pub thread_id: String,

    clock: Rc<dyn Clock>,
    ids: Rc<dyn IdGen>,
    options: NormalizerOptions,

    provider_session_id: RefCell<Option<String>>,
    last_assistant_uuid: RefCell<Option<String>>,

    turn_state: RefCell<Option<Rc<ClaudeTurnState>>>,
    /// The rate-limit bookkeeping of the gap between parent turns (`handle_rate_limit_event`).
    between_turns_rate_limits: RefCell<RateLimitState>,
    /// The parent API message that began streaming while NO turn was open, held frame by frame and replayed into whichever turn opens next
    /// ([`Self::begin_turn`]). A turn the CLI starts by itself (a background task or subagent finished) streams its first message BEFORE the
    /// complete `assistant` frame that opens the synthetic turn, and `send_turn` can land mid-message too. Dropping those frames lost the
    /// `message_start` join key: a snapshot-only twin was minted and left open, `complete_turn` flushed it at `result`, and the opening
    /// paragraph printed again BELOW the final summary.
    pre_turn_stream: RefCell<Option<PreTurnStream>>,
    /// A held message said the session is working again (`wake_started`) and no turn has opened since: if the message is dropped with no
    /// turn, the session goes back to `ready` (`wake_dropped`).
    wake_signalled: Cell<bool>,
    /// The stream join, scoped to the MESSAGE rather than the turn: the parent message streaming now (`message_start`), the content blocks
    /// it streamed in stream order, and how many of its per-block `assistant` frames were matched so far. The CLI emits one complete frame
    /// PER BLOCK, each carrying `content: [thatBlock]`, so a block's position in its frame is always 0, never its stream index; the k-th
    /// per-block frame of a message is its k-th streamed block (`backfill_assistant_text_from_snapshot`). A message can outlive the turn it
    /// started in, so the join is not kept on the turn. Pruned to the new message at each parent `message_start`: a message's per-block
    /// frames all precede its stop.
    stream_message_id: RefCell<Option<String>>,
    /// The turn the parent message streaming now started in (absent for a message held with no turn open until its replay starts it again)
    /// and whether the CLI's run that message belongs to has ENDED: a `result` came while it still streamed. A call its tail streams after
    /// its turn ended is that turn's, not the next one's (`handle_content_block_start`). The two ends differ: after a `result` nothing of
    /// the message can run (fixtures README observations 13, 14 and 22), so such a call is closed at once; after the adapter settled the
    /// turn itself (`send_turn` closing a stale synthetic turn while the CLI's own message streams on) the run goes on and the call runs,
    /// on its message's turn.
    stream_message_turn_id: RefCell<Option<String>>,
    stream_run_ended: Cell<bool>,
    streamed_blocks: RefCell<IndexMap<String, Vec<StreamedBlock>>>,
    snapshot_block_cursor: RefCell<IndexMap<String, usize>>,

    thread_started_emitted: Cell<bool>,
    last_session_state: Cell<Option<RuntimeSessionState>>,
    /// True between the first `status: "compacting"` frame and the status that ends it (or its boundary). A latch, because the CLI sends the
    /// same frame six times per compaction and the phase must open once.
    compacting: Cell<bool>,
    /// Held for exactly ONE frame so the synthetic summary the CLI sends next can ride the marker (`release_pending_compaction`).
    pending_compaction: RefCell<Option<PendingCompaction>>,

    /// The calls without a result. A parent call is keyed by its stream content index, a subagent's by a negative synthetic key
    /// (`nested_tool_seq`); `in_flight_entry` finds either by its `tool_use_id`. Delete with `shift_remove`.
    in_flight_tools: RefCell<IndexMap<i64, Rc<ToolInFlight>>>,
    task_agents: RefCell<IndexMap<String, TaskAgentState>>,
    live_task_ids: RefCell<IndexSet<String>>,
    pending_task_models: RefCell<IndexMap<String, String>>,
    /// Workflow runs by coordinator task id.
    workflow_runs: RefCell<IndexMap<String, Rc<WorkflowRunState>>>,
    step_list: RefCell<IndexMap<String, StepListEntry>>,

    last_known_context_window: Cell<Option<i64>>,
    last_known_total_processed_tokens: Cell<Option<i64>>,
    last_known_token_usage: RefCell<Option<ClaudeTokenUsageSnapshot>>,
    /// The prompt cache the conversation's latest request wrote (idle compaction): its lifetime and when it started (`message_start`'s
    /// arrival: the lifetime runs from the request, not from its response), stamped on every context reading this emits. Cleared by a
    /// compaction, which leaves the conversation on a prefix no earlier request cached.
    prompt_cache_request: RefCell<Option<PromptCacheRequest>>,
    /// True once `getContextUsage` has named `rawMaxTokens`, the window the CLI itself measures against. From then on `result.modelUsage`'s
    /// nominal per-model window must not overwrite it (§7.6).
    context_window_is_authoritative: Cell<bool>,

    expected_model: RefCell<Option<String>>,
    preserved_message_uuids: RefCell<Option<Vec<String>>>,
    scoped_limit_names: RefCell<ClaudeScopedLimitNames>,

    last_init_model: RefCell<Option<String>>,
    init_seen: Cell<bool>,
    /// Completed turns, for `read_thread`'s opaque `ThreadSnapshot` (§4.1). The session seeds it after a rollback. Borrow briefly: every
    /// completed turn pushes here.
    pub turns: RefCell<Vec<ProviderThreadTurnSnapshot>>,
    /// One native message uuid per turn start, in order: the rollback anchors. The session seeds it from the resume cursor. Borrow briefly.
    pub turn_start_message_ids: RefCell<Vec<Option<String>>>,
    /// The same boundaries paired with the turn ids they start, pushed in step with [`Self::turn_start_message_ids`]. A rewind names its cut
    /// by turn id (`RollbackTarget`), and after a fork the uuid no longer equals the turn id, so only the pair can resolve it. Borrow briefly.
    pub turn_boundaries: RefCell<Vec<ClaudeTurnBoundary>>,

    /// The CLI's `/goal`, as this session has reported it (goals §6.1).
    pub goals: ClaudeGoalTracker,
    /// Bumped whenever a goal is set, replaced or restored. A transcript read is applied only if no goal (re)started since it was asked for:
    /// a met row of a goal's PREVIOUS run must never end the run that just began.
    goal_epoch_count: Cell<i64>,

    /// Keys for nested tools in `in_flight_tools`: negative, so they never collide with a stream index.
    nested_tool_seq: Cell<i64>,
    /// A RESUMED subagent (the `Agent` tool's `resume`) keeps the `parent_tool_use_id` of the session that first launched it, so its nested
    /// frames never match the new `task_started.tool_use_id`. Every nested frame does carry `task_description`, and so does the task once
    /// `task_started` (or its first `task_progress`) named it: that is the join. Resolved once per parent id and remembered here.
    nested_parent_aliases: RefCell<IndexMap<String, String>>,
    /// Nested frames whose owner is not known YET (the description arrives on a later `task_progress`), per parent id, in arrival order.
    /// Never released into the parent's timeline: an unattributed subagent frame reads as the parent's own work. Replayed the moment the
    /// owner is known; dropped when the session's live tasks close.
    pending_nested: RefCell<IndexMap<String, Vec<SDKMessage>>>,
    pending_nested_count: Cell<usize>,
}

impl ClaudeNormalizer {
    /// `new ClaudeNormalizer(options)`.
    pub fn new(options: NormalizerOptions) -> Self {
        Self {
            thread_id: options.thread_id.clone(),
            clock: options.clock.clone(),
            ids: options.ids.clone(),
            goals: ClaudeGoalTracker::new(ClaudeGoalTrackerOptions { clock: options.clock.clone(), known_goal: options.known_goal.clone() }),
            options,
            provider_session_id: RefCell::default(),
            last_assistant_uuid: RefCell::default(),
            turn_state: RefCell::default(),
            between_turns_rate_limits: RefCell::default(),
            pre_turn_stream: RefCell::default(),
            wake_signalled: Cell::new(false),
            stream_message_id: RefCell::default(),
            stream_message_turn_id: RefCell::default(),
            stream_run_ended: Cell::new(false),
            streamed_blocks: RefCell::default(),
            snapshot_block_cursor: RefCell::default(),
            thread_started_emitted: Cell::new(false),
            last_session_state: Cell::new(None),
            compacting: Cell::new(false),
            pending_compaction: RefCell::default(),
            in_flight_tools: RefCell::default(),
            task_agents: RefCell::default(),
            live_task_ids: RefCell::default(),
            pending_task_models: RefCell::default(),
            workflow_runs: RefCell::default(),
            step_list: RefCell::default(),
            last_known_context_window: Cell::new(None),
            last_known_total_processed_tokens: Cell::new(None),
            last_known_token_usage: RefCell::default(),
            prompt_cache_request: RefCell::default(),
            context_window_is_authoritative: Cell::new(false),
            expected_model: RefCell::default(),
            preserved_message_uuids: RefCell::default(),
            scoped_limit_names: RefCell::default(),
            last_init_model: RefCell::default(),
            init_seen: Cell::new(false),
            turns: RefCell::default(),
            turn_start_message_ids: RefCell::default(),
            turn_boundaries: RefCell::default(),
            goal_epoch_count: Cell::new(0),
            nested_tool_seq: Cell::new(0),
            nested_parent_aliases: RefCell::default(),
            pending_nested: RefCell::default(),
            pending_nested_count: Cell::new(0),
        }
    }

    /// Moves whenever a goal is set, replaced or restored, or other goal news from stdout goes out; the session captures it when it schedules
    /// a transcript read.
    pub fn goal_epoch(&self) -> i64 {
        self.goal_epoch_count.get()
    }

    /// The CLI's own session id, once any message has carried one.
    pub fn provider_session_id(&self) -> Option<String> {
        self.provider_session_id.borrow().clone()
    }

    /// The uuid of the most recent assistant message: the resume anchor.
    pub fn last_assistant_uuid(&self) -> Option<String> {
        self.last_assistant_uuid.borrow().clone()
    }

    /// The turn in flight.
    pub fn turn_state(&self) -> Option<Rc<ClaudeTurnState>> {
        self.turn_state.borrow().clone()
    }

    /// `turnState?.turnId`.
    pub fn active_turn_id(&self) -> Option<String> {
        self.turn_state.borrow().as_ref().map(|turn| turn.turn_id.clone())
    }

    /// The context window the meter divides by.
    pub fn last_known_context_window(&self) -> Option<i64> {
        self.last_known_context_window.get()
    }

    /// Tokens processed across the thread, as last reported.
    pub fn last_known_total_processed_tokens(&self) -> Option<i64> {
        self.last_known_total_processed_tokens.get()
    }

    /// The last context reading emitted.
    pub fn last_known_token_usage(&self) -> Option<ClaudeTokenUsageSnapshot> {
        self.last_known_token_usage.borrow().clone()
    }

    /// The model this adapter last asked for; a diff against `init` is a reroute.
    pub fn expected_model(&self) -> Option<String> {
        self.expected_model.borrow().clone()
    }

    /// Set [`Self::expected_model`].
    pub fn set_expected_model(&self, model: Option<String>) {
        *self.expected_model.borrow_mut() = model;
    }

    /// The uuids the last compaction preserved, from `compact_metadata.preserved_messages.all_uuids`. `None` means no compaction has been
    /// observed on this session (or it named nothing), which is NOT the same as "nothing survived": a rollback treats it as "no constraint".
    pub fn preserved_message_uuids(&self) -> Option<Vec<String>> {
        self.preserved_message_uuids.borrow().clone()
    }

    /// Scoped usage-window names the last probe saw (§4.1 stable window ids).
    pub fn scoped_limit_names(&self) -> ClaudeScopedLimitNames {
        self.scoped_limit_names.borrow().clone()
    }

    /// Set [`Self::scoped_limit_names`].
    pub fn set_scoped_limit_names(&self, names: ClaudeScopedLimitNames) {
        *self.scoped_limit_names.borrow_mut() = names;
    }

    /// The live task ids, as they are now.
    pub fn live_tasks(&self) -> IndexSet<String> {
        self.live_task_ids.borrow().clone()
    }
}

#[cfg(test)]
#[path = "normalize_test.rs"]
mod normalize_test;
#[cfg(test)]
#[path = "prompt_cache_test.rs"]
mod prompt_cache_test;
