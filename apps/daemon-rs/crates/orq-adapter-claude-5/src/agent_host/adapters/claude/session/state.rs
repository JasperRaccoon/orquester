//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 196-278, 363-370): the tails, the goal walks, the parked cards and the
//! history prefetch a session holds.
use claude_sdk::PermissionUpdate;
use indexmap::IndexMap;
use orq_adapter_claude_4::agent_host::adapters::claude::rollback::ClaudeHistoryMessage;
use orq_agent_host_boxes_1::agent_host::adapter::ApprovalResponseOptions;
use orq_agent_host_support_1::agent_host::support::tail_file::{FileTail, JsonlFileTail};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, CanonicalRequestType};
use rt::time::Timer;
use rt::{Deferred, Promise, Result};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// One read of the transcript's new rows, walked chunk by chunk. What the walk judges by is taken when it is asked for: the turn
/// that ended, whether background work was live then, and the goal epoch.
#[derive(Clone, Debug)]
pub(super) struct TranscriptWalk {
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub at_turn_end: bool,
    pub background_live: bool,
    pub epoch: i64,
    /// How many verdict re-reads came before this walk (0: the turn end's own).
    pub reread: usize,
    /// A met / impossible row may still be on its way: the turn ended with nothing in the background, so the CLI did evaluate. Such a walk that
    /// finds no verdict schedules the next re-read.
    pub awaits_verdict: bool,
}

/// One background shell's output file, tailed.
pub(super) struct BackgroundShellTail {
    pub tail: Rc<FileTail>,
    pub timer: RefCell<Option<Timer>>,
    pub stopped: Cell<bool>,
    /// A poll's read in flight: a drain waits for it, so its bytes land before the completion.
    pub polling: RefCell<Option<Promise<bool>>>,
    /// Set by a drain: no poll is scheduled any more.
    pub draining: Cell<bool>,
}

/// One workflow agent attempt's transcript, tailed into its member's drill-in.
pub(super) struct WorkflowAgentTail {
    pub member_task_id: String,
    pub tail: Rc<JsonlFileTail>,
    /// Its directory was found to be inside the config dir's `projects`, on real paths too.
    pub inside: Cell<bool>,
}

/// One run's transcripts, by path. Shared, as a read in flight goes on with the run it began on.
pub(super) type WorkflowRunTails = Rc<RefCell<IndexMap<String, Rc<WorkflowAgentTail>>>>;

/// An approval card waiting for a person. Taken out of its map before it is settled, so it is settled once.
#[derive(Clone)]
pub(super) struct PendingApproval {
    pub request_id: String,
    pub request_type: CanonicalRequestType,
    pub tool_name: String,
    pub tool_input: Value,
    pub tool_use_id: Option<String>,
    pub suggestions: Option<Vec<PermissionUpdate>>,
    /// The decision, and with a decline the redirect or the user's own words for the subagent that asked. Every delivery of the request awaits it.
    pub decided: Deferred<(ApprovalDecision, ApprovalResponseOptions)>,
}

/// A question card waiting for a person; `None` cancels it.
#[derive(Clone)]
pub(super) struct PendingUserInput {
    pub request_id: String,
    pub tool_input: Value,
    pub tool_use_id: Option<String>,
    pub answered: Deferred<Option<Map<String, Value>>>,
}

/// The resumed transcript's read, begun by `start`.
#[derive(Clone)]
pub(super) struct HistoryPrefetch {
    pub session_id: String,
    pub messages: Promise<Result<Vec<ClaudeHistoryMessage>>>,
}
