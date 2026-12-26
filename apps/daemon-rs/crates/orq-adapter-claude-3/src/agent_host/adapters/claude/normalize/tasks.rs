//! `normalize.ts` 348–409, 2178–2209, 2829–3130, 3480–3712 and 4878–4917: tasks, subagents and background shells.
use super::ClaudeNormalizer;
use claude_sdk::SDKMessage;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, RuntimeEventRaw, RuntimeItemStatus, RuntimeTaskStatus, TaskAgentLinkage};

/// At most this much of the command rides the shell item's one-line detail (UTF-16 units).
const BACKGROUND_SHELL_DETAIL_MAX: usize = 120;
/// The shell item's fixed title; the command itself rides `detail`.
const BACKGROUND_SHELL_TITLE: &str = "Background shell";
pub(super) const BACKGROUND_SHELL_STOPPED_DETAIL: &str = "stopped with the session";

/// A `task_updated` patch's status in the shared vocabulary; `None` for a status this build does not know.
fn claude_task_patch_status(status: &str) -> Option<RuntimeTaskStatus> {
    match status {
        "pending" => Some(RuntimeTaskStatus::Pending),
        "running" => Some(RuntimeTaskStatus::Running),
        "completed" => Some(RuntimeTaskStatus::Completed),
        "failed" => Some(RuntimeTaskStatus::Failed),
        "killed" => Some(RuntimeTaskStatus::Cancelled),
        "paused" => Some(RuntimeTaskStatus::Idle),
        _ => None,
    }
}

/// Task types that are watch loops or shells rather than agents.
pub(super) fn is_background_task_type(task_type: &str) -> bool {
    task_type == "local_bash" || task_type == "shell" || task_type.starts_with("monitor")
}

/// The shell item's bookend.
pub(super) struct ShellItemEnd<'a> {
    pub status: RuntimeItemStatus,
    pub detail: Option<&'a str>,
    /// Rides `data`, beside the input.
    pub exit_code: Option<i64>,
    pub raw: RuntimeEventRaw,
}

impl ClaudeNormalizer {
    /// Remember (and hand over) the output file a background shell just named. Silent for every other tool_result. The `run_in_background`
    /// placeholder is the ONLY place that path is reported while the command runs.
    pub(super) fn note_background_shell_launch(&self, text: &str) {
        todo!()
    }

    /// `system/task_started`.
    pub(super) fn handle_task_started(&self, message: &SDKMessage, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Put a task on the roster: `task.started`, the liveness set, and, for a shell, the `command_execution` item its drill-in renders. Called
    /// from `task_started` and, for a promoted foreground shell, from `task_updated`. `prompt` is the launch's own: it rides this one start,
    /// and a promoted shell has none.
    fn surface_task(&self, task_id: &str, raw: RuntimeEventRaw, prompt: Option<String>) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The shell's own tool row. The CLI streams a background command's output nowhere, it writes it to a file, so without this the drill-in
    /// reads "This agent has not reported anything yet" for the whole run. The task is known to exist.
    fn open_background_shell_item(&self, task_id: &str, raw: RuntimeEventRaw) -> RuntimeEvent {
        todo!()
    }

    /// Close the shell's own row, if it is open.
    pub(super) fn close_background_shell_item(&self, task_id: &str, input: ShellItemEnd<'_>) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// One chunk of a background shell's output file, as an ordinary `command_output` delta on the shell's own item (§4.5). Nothing for an empty
    /// one.
    pub fn background_shell_output(&self, task_id: &str, delta: &str) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// `system/task_progress`.
    pub(super) fn handle_task_progress(&self, message: &SDKMessage, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// `system/task_updated`. The provider does NOT repeat the linkage on this row, so the identity is carried forward from the adapter's own map
    /// (fixtures README observation 4).
    pub(super) fn handle_task_updated(&self, message: &SDKMessage, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// `system/task_notification`: the task's end.
    pub(super) fn handle_task_notification(&self, message: &SDKMessage, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// `system/background_tasks_changed`, a **level** signal: the whole live background set, re-sent whenever membership changes. Deliberately
    /// NOT correlated with the `task_started`/`task_notification` edges (fixtures README observation 18): closing the task here wrote a "Task
    /// stopped" row a moment before the real "Task completed", and the roster fold keeps the FIRST terminal status. It names a task before its
    /// start edge and clears liveness promptly; neither is a roster event, so it emits none.
    pub(super) fn handle_background_tasks_changed(&self, message: &SDKMessage) {
        todo!()
    }

    /// A task's terminal edge closes whatever of its own calls is still open, `failed`, each on its own turn, BEFORE the task's row: a running
    /// state never outlives its owner.
    pub(super) fn close_in_flight_tools_of(&self, task_id: &str, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// A subagent this adapter put on the roster, never a shell or a suppressed task.
    pub(super) fn is_surfaced_subagent(&self, task_id: &str) -> bool {
        todo!()
    }

    /// The identity every row of a task repeats (§4.2); empty for a task nobody named.
    pub(super) fn task_linkage_for(&self, task_id: &str) -> TaskAgentLinkage {
        todo!()
    }
}
