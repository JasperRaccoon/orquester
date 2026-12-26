//! What the normaliser remembers between frames.
use claude_sdk::SDKMessage;
use indexmap::{IndexMap, IndexSet};
use orq_adapter_claude_2::agent_host::adapters::claude::workflow::WorkflowAgentEntry;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, RuntimeEvent, RuntimePlanStepStatus, RuntimeTaskStatus, TaskRunHandles, TaskWorkflowPhase,
};
use rt::json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Cap on buffered nested frames awaiting an owner (see `ClaudeNormalizer::pending_nested`).
pub(super) const MAX_PENDING_NESTED_FRAMES: usize = 600;
/// How far up an agent's launchers `outlives_parent_turn` looks.
pub(super) const MAX_OWNER_DEPTH: usize = 8;
pub(super) const MAX_PENDING_TASK_MODELS: usize = 64;

/// One assistant text block of the turn. The same object is in the turn's map and in its order list.
#[derive(Clone, Debug)]
pub(super) struct AssistantTextBlockState {
    pub item_id: String,
    pub block_index: i64,
    pub emitted_text_delta: bool,
    pub fallback_text: String,
    pub stream_closed: bool,
    pub completion_emitted: bool,
}
pub(super) type SharedTextBlock = Rc<RefCell<AssistantTextBlockState>>;

/// A call whose result has not come. Replaced whole in the map when its input grows.
#[derive(Clone, Debug)]
pub(super) struct ToolInFlight {
    pub item_id: String,
    pub item_type: CanonicalItemType,
    pub tool_name: String,
    pub title: String,
    pub detail: Option<String>,
    pub input: Map<String, Value>,
    pub partial_input_json: String,
    pub last_emitted_input_fingerprint: Option<String>,
    pub agent_id: Option<String>,
    pub parent_tool_use_id: Option<String>,
    /// The turn the call STARTED in; absent for a call a background agent started between parent turns. Every event of the call rides it,
    /// never the turn active when the event is emitted: a background subagent's result lands after the parent's turn has ended, and a call
    /// whose rows carry two turn ids reads as two calls (the GUI keys a call `tool:<turn>:<id>`). A woken parent's first message is held and
    /// replayed into the turn that opens next (`pre_turn_stream`), so its calls start on that turn. A parent call registered while no turn
    /// is open outside a held message, the tail of a message whose turn ended while it still streamed, rides the turn its MESSAGE streamed
    /// in (`stream_message_turn_id`), never the next turn to open. No call is ever assigned a turn late.
    pub turn_id: Option<String>,
}

/// One task the CLI named.
#[derive(Clone, Debug, Default)]
pub(super) struct TaskAgentState {
    pub task_id: String,
    pub tool_use_id: Option<String>,
    pub description: Option<String>,
    pub subagent_type: Option<String>,
    pub task_type: Option<String>,
    pub workflow_name: Option<String>,
    pub owning_agent_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub output_file: Option<String>,
    /// The provider's own `is_backgrounded`, once it has said.
    pub is_backgrounded: Option<bool>,
    /// The command the launching Bash call ran, for the shell's own item.
    pub command: Option<String>,
    /// True once `task.started` has been emitted for this task.
    pub surfaced: bool,
    /// True when this adapter DECIDED not to surface the task: a foreground `local_bash` (already the blocking tool call's own row), or an
    /// `ambient`/`skip_transcript` housekeeping task. Distinct from "not surfaced yet": a task first seen on `background_tasks_changed` is
    /// neither, so an orphan notification for it still reaches the roster (§4.5).
    pub suppressed: bool,
    /// Set while this shell's `command_execution` item is open.
    pub shell_item_open: bool,
    /// A workflow coordinator's phases, from its latest `workflow_progress` snapshot.
    pub phases: Option<Vec<TaskWorkflowPhase>>,
    /// A workflow coordinator's run handles, from its `Workflow` tool's result.
    pub run_handles: Option<TaskRunHandles>,
}

/// One agent slot of a workflow run, as its member rows last described it.
#[derive(Clone, Debug)]
pub(super) struct WorkflowMemberState {
    pub task_id: String,
    pub entry: WorkflowAgentEntry,
    pub fingerprint: String,
    pub status: RuntimeTaskStatus,
    /// The attempt whose `task.started` went out.
    pub started_attempt: Option<i64>,
    /// Terminal row written for the current attempt.
    pub settled: bool,
    /// Transcript records already projected, by uuid: a re-read never repeats one.
    pub projected: IndexSet<String>,
}
pub(super) type SharedWorkflowMember = Rc<RefCell<WorkflowMemberState>>;

/// A workflow run's members, keyed by slot index.
#[derive(Debug, Default)]
pub(super) struct WorkflowRunState {
    pub members: RefCell<IndexMap<i64, SharedWorkflowMember>>,
    /// The run has ended: a late snapshot must not reopen its members.
    pub settled: Cell<bool>,
    /// Attempt ids whose transcript was handed to the session to tail.
    pub tailed: RefCell<IndexSet<String>>,
}

/// What `workflow_member_of` finds.
#[derive(Clone, Debug)]
pub(super) struct FoundWorkflowMember {
    pub run: Rc<WorkflowRunState>,
    pub member: SharedWorkflowMember,
    pub coordinator_task_id: String,
}

/// One entry of the `TaskCreate`/`TaskUpdate` step list, NOT `TodoWrite` on this CLI.
#[derive(Clone, Debug)]
pub(super) struct StepListEntry {
    pub id: String,
    pub subject: String,
    pub status: RuntimePlanStepStatus,
    pub blocked_by: IndexSet<String>,
}

/// The part of a turn's state a `rate_limit_event` writes, also kept between turns.
#[derive(Clone, Debug, Default)]
pub(super) struct RateLimitState {
    pub rejected_types: IndexSet<String>,
    /// The reset time each rejected window named (ISO), keyed like `rejected_types`: a failed result's usage-limit error carries the latest
    /// of the windows still rejected (workflows §5.4).
    pub rejected_resets: IndexMap<String, String>,
    pub announced_keys: IndexSet<String>,
}

/// The turn in flight. Shared: a caller may keep it past the turn's end, as TS keeps the object.
#[derive(Debug, Default)]
pub struct ClaudeTurnState {
    pub turn_id: String,
    pub started_at: String,
    /// True for turns auto-started by assistant output arriving without an active turn (background agent output between user prompts).
    /// Synthetic turns are auto-closed by the next `send_turn`; real turns are steered instead.
    pub synthetic: bool,
    /// The API messages of the turn, as the CLI sent them.
    pub(super) items: RefCell<Vec<Value>>,
    /// Keyed by `text_block_key`: the API message the block belongs to PLUS its content index. A Claude "turn" spans one API message per
    /// tool round-trip and every message restarts its indexes at 0, so an index-only key handed a later message's text block the FIRST
    /// message's item, and a long turn's final summary ended up inside its opening bubble.
    pub(super) assistant_text_blocks: RefCell<IndexMap<String, SharedTextBlock>>,
    pub(super) assistant_text_block_order: RefCell<Vec<SharedTextBlock>>,
    pub(super) captured_proposed_plan_keys: RefCell<IndexSet<String>>,
    pub(super) latest_assistant_usage: RefCell<Option<Value>>,
    pub(super) compacted_since_latest_assistant_usage: Cell<bool>,
    pub(super) has_subagents: Cell<bool>,
    pub(super) authentication_failure_message: RefCell<Option<String>>,
    pub(super) rate_limits: RefCell<RateLimitState>,
    pub(super) latest_assistant_rate_limited: Cell<bool>,
}

/// One content block the parent message streamed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StreamedBlock {
    pub index: i64,
    /// `unknown` when the block's `type` is no string.
    pub block_type: String,
}

/// A `compact_boundary`'s events, waiting for the summary frame. `anchor_uuid` is `compact_metadata.preserved_messages.anchor_uuid`, the
/// summary frame's own uuid, and the only honest join between the two frames.
#[derive(Clone, Debug)]
pub(super) struct PendingCompaction {
    pub events: Vec<RuntimeEvent>,
    pub anchor_uuid: Option<String>,
}

/// The latest request's prompt cache. `ttl_ms: None`: that request wrote no cache entry, so the expiry is unknown.
#[derive(Clone, Debug)]
pub(super) struct PromptCacheRequest {
    pub message_id: Option<String>,
    pub requested_at_ms: i64,
    pub ttl_ms: Option<i64>,
}

/// The parent message held until a turn opens: its `stream_event` frames, consecutive deltas of one block merged.
pub(super) type PreTurnStream = Vec<SDKMessage>;
