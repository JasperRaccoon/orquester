//! Port of packages/api/src/agent-chat/open-work.ts
//!
//! The work a thread still has running, read off its activity list: the tool calls no row has closed yet, and the
//! background tasks (a shell, a watch loop) with no `task.completed`.
//!
//! Each open unit has an OPENING row, the one row that says what the work is: a call's title and command, a shell's
//! description. The fold's retention trim keeps it while the work runs, for the most recently active of the units a cut
//! would drop (`OPEN_WORK_RETENTION_LIMIT`), and the MCP's snapshot-only history reads pass it over as a row kept whatever
//! its age.
//!
//! - A **call** is keyed by its non-blank `payload.toolUseId`. It is open while the list holds one of its
//!   [`CALL_OPENER_KINDS`] rows and none of its [`CALL_CLOSER_KINDS`] rows: a closer in the list ends it, whatever follows.
//!   Its opening row is its first opener in list order, its latest lifecycle row its newest opener, and its last activity
//!   the position of its newest `tool.*` row, a streamed `tool.output` chunk included, so a call still printing reads as
//!   active and one a crash left open does not.
//! - A **background task** is keyed by its non-blank `payload.taskId`. It is open while the list holds a `task.started` of
//!   it that is not an agent's (`agentKind: "agent"`; an unstamped row is background, as the roster reads it) and no
//!   `task.completed` of it. Its opening row is that `task.started`, the first should there be several; its last activity
//!   the position of its newest `task.*` row or of the newest row it owns (`agent_id` equal to the task id: a Claude
//!   shell's own `bgshell:<taskId>` output rows).
//!
//! **The list is all it reads**, so a finished call reads open again once its closer has left the window while a later
//! opener-kind row of the same call is still in it, and the trim then keeps that row, within its cap. An opener can follow
//! a completion (Grok's adapter remembers only the last 1 024 finished calls; an older host's log can hold such rows), a
//! closer stamped with another owner can age out of its own window first, and a rewind can remove only the turn holding the
//! closer. All deterministic, a function of the list, which is all the fold needs.
//!
//! **What this decides, retention keeps**: changing a definition here changes what the fold produces from the same log, so
//! it means bumping `FOLD_SNAPSHOT_VERSION` with it. A `state.json` folded by the old rule is otherwise trusted, and
//! carries the old answer forward for good.
//!
//! Positions are indexes into the list given.

use orq_api_agent_chat_4::api_pkg::agent_chat::thread::ThreadActivityItem;
use std::rc::Rc;

/// The lifecycle kinds that open a call: the first one in list order is its opening row.
pub const CALL_OPENER_KINDS: &[&str] = &["tool.started", "tool.updated"];

/// The lifecycle kinds that close a call: a denied call never ran, a completed one is over.
pub const CALL_CLOSER_KINDS: &[&str] = &["tool.completed", "tool.denied"];

/// A tool call no row has closed yet. Its rows are the list's own objects, shared.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenCall {
    pub tool_use_id: String,
    /// The call's first opener row in list order: the row that names it.
    pub opening: Rc<ThreadActivityItem>,
    pub opening_index: usize,
    /// The call's newest opener row: its latest title, command and status.
    pub latest_lifecycle: Rc<ThreadActivityItem>,
    /// The position of the call's newest `tool.*` row, a streamed chunk included.
    pub last_active_index: usize,
}

/// A background task (a shell, a watch loop) with no `task.completed`.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenBackgroundTask {
    pub task_id: String,
    /// Its first `task.started` that is not an agent's: the row that names it.
    pub start: Rc<ThreadActivityItem>,
    pub start_index: usize,
    /// The position of its newest `task.*` row or of the newest row it owns (`agent_id`).
    pub last_active_index: usize,
}

/// [`open_work_of`]'s answer: each list in the order of the units' opening rows.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct OpenWork {
    pub calls: Vec<OpenCall>,
    pub tasks: Vec<OpenBackgroundTask>,
}

/// The calls and background tasks `activities` shows running, with their opening rows.
pub fn open_work_of(_activities: &[Rc<ThreadActivityItem>]) -> OpenWork {
    todo!()
}
