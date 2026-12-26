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
use rt::{json, str16};
use serde_json::Value;
use std::collections::HashMap;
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

struct CallFacts<'a> {
    tool_use_id: &'a str,
    /// The call's first opener and its newest one, with the first one's position.
    openers: Option<(usize, &'a Rc<ThreadActivityItem>, &'a Rc<ThreadActivityItem>)>,
    last_active: usize,
    closed: bool,
}

struct TaskFacts<'a> {
    task_id: &'a str,
    start: Option<(usize, &'a Rc<ThreadActivityItem>)>,
    last_active: usize,
    closed: bool,
}

/// `payload[key]` when it is a string with something in it.
fn id_in<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.as_object()?.get(key)?.as_str().filter(|id| !str16::trim(id).is_empty())
}

/// The calls and background tasks `activities` shows running, with their opening rows.
pub fn open_work_of(activities: &[Rc<ThreadActivityItem>]) -> OpenWork {
    let (mut calls, mut call_of) = (Vec::<CallFacts>::new(), HashMap::<&str, usize>::new());
    let (mut tasks, mut task_of) = (Vec::<TaskFacts>::new(), HashMap::<&str, usize>::new());
    // Pushed the moment a unit's opening row is found, so already in list order.
    let (mut opened_calls, mut started_tasks) = (Vec::<usize>::new(), Vec::<usize>::new());
    for (index, activity) in activities.iter().enumerate() {
        let kind = activity.activity_kind.as_str();
        if kind.starts_with("tool.") {
            if let Some(tool_use_id) = id_in(&activity.payload, "toolUseId") {
                let at = *call_of.entry(tool_use_id).or_insert_with(|| {
                    calls.push(CallFacts { tool_use_id, openers: None, last_active: index, closed: false });
                    calls.len() - 1
                });
                let call = &mut calls[at];
                call.last_active = index;
                if CALL_OPENER_KINDS.contains(&kind) {
                    match &mut call.openers {
                        Some((_, _, latest)) => *latest = activity,
                        None => {
                            call.openers = Some((index, activity, activity));
                            opened_calls.push(at);
                        }
                    }
                } else if CALL_CLOSER_KINDS.contains(&kind) {
                    call.closed = true;
                }
            }
        } else if kind.starts_with("task.")
            && let Some(task_id) = id_in(&activity.payload, "taskId")
        {
            let at = *task_of.entry(task_id).or_insert_with(|| {
                tasks.push(TaskFacts { task_id, start: None, last_active: index, closed: false });
                tasks.len() - 1
            });
            let task = &mut tasks[at];
            task.last_active = index;
            if kind == "task.started" {
                if task.start.is_none() && json::get_str(&activity.payload, &["agentKind"]) != Some("agent") {
                    task.start = Some((index, activity));
                    started_tasks.push(at);
                }
            } else if kind == "task.completed" {
                task.closed = true;
            }
        }
        // A row a task owns is its activity too. One written before the task's first `task.*` row cannot be its newest, so
        // only a known task is moved. (An empty owner is no task's id.)
        if let Some(at) = activity.agent_id.as_deref().and_then(|owner| task_of.get(owner)) {
            tasks[*at].last_active = index;
        }
    }

    let open_calls = opened_calls.into_iter().map(|at| &calls[at]).filter(|call| !call.closed).filter_map(|call| {
        let (opening_index, opening, latest) = call.openers?;
        Some(OpenCall {
            tool_use_id: call.tool_use_id.to_owned(),
            opening: opening.clone(),
            opening_index,
            latest_lifecycle: latest.clone(),
            last_active_index: call.last_active,
        })
    });
    let open_tasks = started_tasks.into_iter().map(|at| &tasks[at]).filter(|task| !task.closed).filter_map(|task| {
        let (start_index, start) = task.start?;
        Some(OpenBackgroundTask { task_id: task.task_id.to_owned(), start: start.clone(), start_index, last_active_index: task.last_active })
    });
    OpenWork { calls: open_calls.collect(), tasks: open_tasks.collect() }
}

#[cfg(test)]
#[path = "open_work_test.rs"]
mod open_work_test;
