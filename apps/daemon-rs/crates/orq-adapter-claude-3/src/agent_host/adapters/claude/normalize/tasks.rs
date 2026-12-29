//! `normalize.ts` 348–409, 2178–2209, 2829–3130, 3480–3712 and 4878–4917: tasks, subagents and background shells.
use super::demux::holder;
use super::events::EventExtra;
use super::state::{TaskAgentState, ToolInFlight};
use super::{BackgroundShellChange, ClaudeNormalizer, background_shell_item_id, parse_background_shell_exit_code};
use claude_sdk::SDKMessage;
use indexmap::IndexSet;
use orq_adapter_claude_1::agent_host::adapters::claude::classify::trimmed_string;
use orq_adapter_claude_1::agent_host::adapters::claude::usage::normalize_task_usage;
use orq_adapter_claude_2::agent_host::adapters::claude::workflow::{WORKFLOW_TASK_TYPE, parse_workflow_progress};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, ContentDeltaPayload, ItemLifecyclePayload, RuntimeContentStreamKind, RuntimeEvent, RuntimeEventBase,
    RuntimeEventBody, RuntimeEventRaw, RuntimeItemStatus, RuntimeTaskCompletedStatus, RuntimeTaskStatus, TaskAgentLinkage,
    TaskCompletedPayload, TaskProgressPayload, TaskStartedPayload, TaskUpdatedPayload, non_blank,
};
use rt::json::{self, Map, Value};
use rt::{Error, Result, str16};
use serde_json::json;

/// At most this much of the command rides the shell item's one-line detail (UTF-16 units).
const BACKGROUND_SHELL_DETAIL_MAX: usize = 120;
/// The shell item's fixed title; the command itself rides `detail`.
const BACKGROUND_SHELL_TITLE: &str = "Background shell";
pub(super) const BACKGROUND_SHELL_STOPPED_DETAIL: &str = "stopped with the session";

struct BackgroundShellLaunch {
    task_id: String,
    output_file: String,
}

/// The tool_result the CLI writes when a `run_in_background` Bash starts. It is the ONLY place the output file's path is reported while the
/// command runs: `task_notification.output_file` arrives when it is already over.
fn parse_background_shell_launch(text: &str) -> Option<BackgroundShellLaunch> {
    let launch = rt::re!(r"Command running in background with ID:\s*([^\s.]+)\.?\s*Output is being written to:\s*([\s\S]+)");
    let found = launch.exec(text)?;
    let task_id = found.get(1).unwrap_or("").to_owned();
    let rest = found.get(2).unwrap_or("");
    let path = match rest.split_once(". You will be notified") {
        Some((path, _)) => path,
        None => {
            let path = rest.split(str16::is_whitespace).next().unwrap_or("");
            path.strip_suffix('.').unwrap_or(path)
        }
    };
    let output_file = str16::trim(path).to_owned();
    (!task_id.is_empty() && !output_file.is_empty()).then_some(BackgroundShellLaunch { task_id, output_file })
}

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

/// One line of the command, bounded: the row is fixed-height.
fn background_shell_detail(command: Option<&str>) -> Option<String> {
    let first_line = str16::trim(command?.split('\n').next().unwrap_or(""));
    if first_line.is_empty() {
        return None;
    }
    if str16::len(first_line) <= BACKGROUND_SHELL_DETAIL_MAX {
        return Some(first_line.to_owned());
    }
    Some(format!("{}…", &first_line[..str16::byte_index(first_line, BACKGROUND_SHELL_DETAIL_MAX - 1)]))
}

/// Task types that are watch loops or shells rather than agents.
pub(super) fn is_background_task_type(task_type: &str) -> bool {
    task_type == "local_bash" || task_type == "shell" || task_type.starts_with("monitor")
}

fn is_agent_flavoured(task_type: Option<&str>, agent_id: Option<&str>) -> bool {
    if task_type.is_some_and(is_background_task_type) {
        return false;
    }
    if agent_id.is_some_and(|id| !id.is_empty()) {
        return task_type.is_some();
    }
    true
}

/// The shell item's payload, without its end.
fn shell_payload(agent: &TaskAgentState, status: RuntimeItemStatus, detail: Option<String>, exit_code: Option<i64>) -> ItemLifecyclePayload {
    let mut input = Map::new();
    if let Some(command) = &agent.command {
        input.insert("command".to_owned(), json!(command));
    }
    if let Some(description) = &agent.description {
        input.insert("description".to_owned(), json!(description));
    }
    let mut data = json!({ "toolName": "Bash", "input": input, "background": true });
    if let Some(exit_code) = exit_code {
        data["exitCode"] = json!(exit_code);
    }
    ItemLifecyclePayload {
        status: Some(status),
        title: Some(BACKGROUND_SHELL_TITLE.to_owned()),
        detail: detail.or_else(|| background_shell_detail(agent.command.as_deref())),
        agent_id: Some(agent.task_id.clone()),
        data: Some(data),
        ..ItemLifecyclePayload::new(CanonicalItemType::CommandExecution)
    }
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
    /// Remember (and hand over) the output file a background shell just named. Silent for every other tool_result: a file, a page or a
    /// command's output can quote the CLI's sentence, and the path it names must not be read. The sentence is the CLI's own when the frame
    /// names the same task as moved to the background, or when the call asked for the background.
    pub(super) fn note_background_shell_launch(&self, tool: &ToolInFlight, text: &str, tool_use_result: Option<&Map<String, Value>>) {
        if tool.item_type != CanonicalItemType::CommandExecution {
            return;
        }
        let Some(BackgroundShellLaunch { task_id, output_file }) = parse_background_shell_launch(text) else {
            return;
        };
        let is_launch = match tool_use_result.and_then(|result| result.get("backgroundTaskId")).and_then(Value::as_str) {
            Some(reported) => reported == task_id,
            None => tool.input.get("run_in_background") == Some(&Value::Bool(true)),
        };
        if !is_launch {
            return;
        }
        {
            // The path is worth keeping even if the start edge has not arrived: the linkage on every later row carries it.
            let mut agents = self.task_agents.borrow_mut();
            let agent = agents
                .entry(task_id.clone())
                .or_insert_with(|| TaskAgentState { task_id: task_id.clone(), ..Default::default() });
            agent.output_file = Some(output_file.clone());
            if agent.suppressed {
                return;
            }
        }
        if let Some(on_background_shell) = &self.options.on_background_shell {
            on_background_shell(BackgroundShellChange::Tail { task_id, output_file });
        }
    }

    /// Tell the session a shell's tail must stop.
    fn stop_shell_tail(&self, task_id: &str) {
        if let Some(on_background_shell) = &self.options.on_background_shell {
            on_background_shell(BackgroundShellChange::Stop { task_id: task_id.to_owned() });
        }
    }

    /// Tell the session the live set as it is now.
    fn live_tasks_changed(&self) {
        if let Some(on_live_tasks_changed) = &self.options.on_live_tasks_changed {
            on_live_tasks_changed(&self.live_tasks());
        }
    }

    /// `system/task_started`.
    pub(super) fn handle_task_started(&self, message: &SDKMessage, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        let task_id = message.str("task_id").unwrap_or_default();
        let tool_use_id = message.str("tool_use_id");
        let task_type = message.str("task_type");
        // A task launched by a tool that itself ran inside a subagent is agent-internal: a subagent's background shell, not parent work.
        let launching_tool = tool_use_id.and_then(|id| self.in_flight_entry(id)).map(|(_, tool)| tool);
        let owning_agent_id = launching_tool.as_ref().and_then(|tool| tool.agent_id.clone());

        if let Some(turn) = self.turn_state()
            && is_agent_flavoured(task_type, owning_agent_id.as_deref())
        {
            turn.has_subagents.set(true);
        }

        let launch_input = |key: &str| launching_tool.as_ref().and_then(|tool| tool.input.get(key));
        let buffered = tool_use_id.and_then(|id| self.pending_task_models.borrow_mut().shift_remove(id));
        let model = buffered.or_else(|| trimmed_string(launch_input("model"))).or_else(|| self.expected_model());
        let effort = trimmed_string(launch_input("effort"))
            .or_else(|| launch_input("effort").filter(|effort| effort.is_number()).map(json::string));

        let is_backgrounded = message.get("is_backgrounded").and_then(Value::as_bool);
        let is_shell = task_type.is_some_and(is_background_task_type);
        // A `run_in_background: false` Bash is the blocking tool call's own row: surfacing it flashed a roster row for EVERY foreground
        // command. Housekeeping tasks are not activity at all and the SDK says so outright.
        let flagged = |key: &str| message.get(key) == Some(&Value::Bool(true));
        let suppressed = flagged("ambient") || flagged("skip_transcript") || (is_backgrounded == Some(false) && is_shell);
        // The prompt THIS launch was given, verbatim, for the top of the agent's drill-in: the frame's own (fixture 07, line 38), else
        // its launching call's input. A resume's frame and call are the resume's own, so a relaunch never repeats the first launch's prompt.
        // Never a shell's: its command is its description.
        let prompt = if is_shell {
            None
        } else {
            non_blank(message.str("prompt")).or_else(|| non_blank(launch_input("prompt")?.as_str())).map(str::to_owned)
        };

        let owned = |key: &str| message.str(key).map(str::to_owned);
        let mut agent = TaskAgentState {
            task_id: task_id.to_owned(),
            tool_use_id: tool_use_id.map(str::to_owned),
            description: owned("description").or_else(|| trimmed_string(launch_input("description"))),
            subagent_type: owned("subagent_type"),
            task_type: task_type.map(str::to_owned),
            workflow_name: owned("workflow_name"),
            owning_agent_id,
            model,
            effort,
            is_backgrounded,
            // Remembered even while suppressed: a Ctrl+B promotion later needs the command, and by then the launching tool may be long gone.
            command: trimmed_string(launch_input("command")),
            suppressed,
            ..Default::default()
        };
        {
            let mut agents = self.task_agents.borrow_mut();
            // A `Workflow` call's or a background Bash's result can beat the start edge: what it already said about the task is kept.
            if let Some(known) = agents.get(task_id) {
                agent.run_handles = known.run_handles.clone();
                agent.phases = known.phases.clone();
                agent.output_file = known.output_file.clone();
            }
            agents.insert(task_id.to_owned(), agent);
        }

        let mut events = if suppressed { Vec::new() } else { self.surface_task(task_id, raw, prompt) };
        // After the task is live: only a live task can own the frames that name it by its description.
        events.extend(self.flush_pending_nested());
        events
    }

    /// Put a task on the roster: `task.started`, the liveness set, and, for a shell, the `command_execution` item its drill-in renders. Called
    /// from `task_started` and, for a promoted foreground shell, from `task_updated`. `prompt` is the launch's own: it rides this one start,
    /// and a promoted shell has none.
    fn surface_task(&self, task_id: &str, raw: RuntimeEventRaw, prompt: Option<String>) -> Vec<RuntimeEvent> {
        let (owning_agent_id, description, is_backgrounded, is_shell) = {
            let mut agents = self.task_agents.borrow_mut();
            let Some(agent) = agents.get_mut(task_id).filter(|agent| !agent.surfaced) else {
                return Vec::new();
            };
            agent.surfaced = true;
            agent.suppressed = false;
            let is_shell = agent.task_type.as_deref().is_some_and(is_background_task_type);
            (agent.owning_agent_id.clone(), agent.description.clone(), agent.is_backgrounded, is_shell)
        };
        self.live_task_ids.borrow_mut().insert(task_id.to_owned());
        self.live_tasks_changed();

        let base = self.task_base(owning_agent_id, raw.clone());
        let payload = TaskStartedPayload {
            linkage: self.task_linkage_for(task_id),
            task_id: task_id.to_owned(),
            description,
            is_backgrounded,
            prompt,
        };
        let mut events = vec![RuntimeEvent::new(base, RuntimeEventBody::TaskStarted(payload))];
        if is_shell {
            events.extend(self.open_background_shell_item(task_id, raw));
        }
        events
    }

    /// The envelope of a task's row: the turn in flight, and the agent that owns the task.
    fn task_base(&self, agent_id: Option<String>, raw: RuntimeEventRaw) -> RuntimeEventBase {
        self.base(EventExtra { turn_id: self.active_turn_id(), agent_id, raw: Some(raw), ..Default::default() })
    }

    /// The envelope of a background shell's own item.
    fn shell_base(&self, task_id: &str, raw: Option<RuntimeEventRaw>) -> RuntimeEventBase {
        let item_id = background_shell_item_id(task_id);
        self.base(EventExtra {
            turn_id: self.active_turn_id(),
            item_id: Some(item_id.clone()),
            provider_item_id: Some(item_id),
            agent_id: Some(task_id.to_owned()),
            raw,
            ..Default::default()
        })
    }

    /// The shell's own tool row. The CLI streams a background command's output nowhere, it writes it to a file, so without this the drill-in
    /// reads "This agent has not reported anything yet" for the whole run. `None` for a task nobody named.
    fn open_background_shell_item(&self, task_id: &str, raw: RuntimeEventRaw) -> Option<RuntimeEvent> {
        let payload = {
            let mut agents = self.task_agents.borrow_mut();
            let agent = agents.get_mut(task_id)?;
            agent.shell_item_open = true;
            shell_payload(agent, RuntimeItemStatus::InProgress, None, None)
        };
        Some(RuntimeEvent::new(self.shell_base(task_id, Some(raw)), RuntimeEventBody::ItemStarted(payload)))
    }

    /// Close the shell's own row, if it is open.
    pub(super) fn close_background_shell_item(&self, task_id: &str, input: ShellItemEnd<'_>) -> Vec<RuntimeEvent> {
        let payload = {
            let mut agents = self.task_agents.borrow_mut();
            let Some(agent) = agents.get_mut(task_id).filter(|agent| agent.shell_item_open) else {
                return Vec::new();
            };
            agent.shell_item_open = false;
            shell_payload(agent, input.status, input.detail.map(str::to_owned), input.exit_code)
        };
        vec![RuntimeEvent::new(self.shell_base(task_id, Some(input.raw)), RuntimeEventBody::ItemCompleted(payload))]
    }

    /// One chunk of a background shell's output file, as an ordinary `command_output` delta on the shell's own item. Nothing for an empty
    /// one.
    pub fn background_shell_output(&self, task_id: &str, delta: &str) -> Vec<RuntimeEvent> {
        if delta.is_empty() {
            return Vec::new();
        }
        let payload = ContentDeltaPayload::new(RuntimeContentStreamKind::CommandOutput, delta);
        vec![RuntimeEvent::new(self.shell_base(task_id, None), RuntimeEventBody::ContentDelta(payload))]
    }

    /// `system/task_progress`.
    pub(super) fn handle_task_progress(&self, message: &SDKMessage, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        let task_id = message.str("task_id").unwrap_or_default();
        if let Some(agent) = self.task_agents.borrow_mut().get_mut(task_id)
            && agent.description.is_none()
        {
            // A resumed subagent's `task_started` may carry no description; its first progress does, and that is the join a nested frame needs.
            // ONLY then: a progress frame's `description` is the agent's live activity ("Reading b.txt", fixtures README obs. 4), not the
            // task's name.
            agent.description = trimmed_string(message.get("description"));
        }
        // A subagent's `usage.total_tokens` is ITS cumulative spend, and it is roster data only. Only the main agent's own frames move the
        // meter.
        let usage = normalize_task_usage(message.get("usage"));
        let snapshot = parse_workflow_progress(message);
        let agents = snapshot.map(|snapshot| {
            self.note_workflow_phases(task_id, snapshot.phases, message.get("summary"));
            snapshot.agents
        });
        // A workflow's frame speaks for the agent that moved last: `description` is "<phase>: <label>" and `last_tool_name` is that LABEL,
        // never a tool (fixture 17). So the run's activity line is the description, and the tool belongs on the member's own row.
        let workflow = agents.is_some()
            || self.task_agents.borrow().get(task_id).is_some_and(|agent| agent.task_type.as_deref() == Some(WORKFLOW_TASK_TYPE));
        let mut linkage = self.task_linkage_for(task_id);
        let base = self.task_base(linkage.agent_id.clone(), raw.clone());
        let owned = |key: &str| message.str(key).map(str::to_owned);
        linkage.role = owned("subagent_type").or(linkage.role);
        let payload = TaskProgressPayload {
            linkage,
            task_id: task_id.to_owned(),
            description: owned("description").unwrap_or_default(),
            summary: owned(if workflow { "description" } else { "summary" }),
            usage,
            last_tool_name: owned("last_tool_name").filter(|_| !workflow),
            status: None,
            error: None,
        };
        let mut events = vec![RuntimeEvent::new(base, RuntimeEventBody::TaskProgress(payload))];
        if let Some(agents) = agents {
            events.extend(self.workflow_member_events(task_id, &agents, &raw));
        }
        events.extend(self.flush_pending_nested());
        events
    }

    /// `system/task_updated`. The provider does NOT repeat the linkage on this row, so the identity is carried forward from the adapter's own map
    /// (fixtures README observation 4).
    pub(super) fn handle_task_updated(&self, message: &SDKMessage, raw: RuntimeEventRaw) -> Result<Vec<RuntimeEvent>> {
        let task_id = message.str("task_id").unwrap_or_default();
        let known = self.task_agents.borrow().contains_key(task_id);
        let patched = holder(message.get("patch"), if known { "is_backgrounded" } else { "status" })?;
        let patch = |key: &str| patched.get(key);
        let is_backgrounded = patch("is_backgrounded").and_then(Value::as_bool);
        let mut events = Vec::new();
        let promoted = is_backgrounded.is_some_and(|is_backgrounded| {
            self.task_agents.borrow_mut().get_mut(task_id).is_some_and(|agent| {
                agent.is_backgrounded = Some(is_backgrounded);
                is_backgrounded && !agent.surfaced && agent.suppressed
            })
        });
        if promoted {
            // The user pressed Ctrl+B (or ran `background`) on a foreground shell. It becomes background work at exactly this moment, so its
            // whole roster life starts here: the start row first, then this update.
            events.extend(self.surface_task(task_id, raw.clone(), None));
        }
        if self.is_suppressed(task_id) {
            // Never surfaced, and not being promoted: it stays the blocking tool call's own row and owns nothing on the roster.
            return Ok(events);
        }
        let status = patch("status").and_then(Value::as_str).and_then(claude_task_patch_status);
        if matches!(status, Some(RuntimeTaskStatus::Completed | RuntimeTaskStatus::Failed | RuntimeTaskStatus::Cancelled)) {
            self.end_liveness(task_id);
            events.extend(self.close_in_flight_tools_of(task_id, &raw));
            let outcome = if status == Some(RuntimeTaskStatus::Completed) {
                RuntimeTaskCompletedStatus::Completed
            } else {
                RuntimeTaskCompletedStatus::Stopped
            };
            events.extend(self.settle_workflow_members(task_id, outcome, &raw));
        }
        let ended_at = patch("end_time").and_then(json::num).and_then(|ms| rt::date::Date::new(ms).to_iso_string().ok());
        let linkage = self.task_linkage_for(task_id);
        let base = self.task_base(linkage.agent_id.clone(), raw);
        let text = |key: &str| patch(key).and_then(Value::as_str).map(str::to_owned);
        let payload = TaskUpdatedPayload {
            linkage,
            task_id: task_id.to_owned(),
            status,
            description: text("description"),
            error: text("error"),
            ended_at,
            is_backgrounded,
        };
        events.push(RuntimeEvent::new(base, RuntimeEventBody::TaskUpdated(payload)));
        Ok(events)
    }

    fn is_suppressed(&self, task_id: &str) -> bool {
        self.task_agents.borrow().get(task_id).is_some_and(|agent| agent.suppressed)
    }

    /// Take the task out of the live set, telling the session when it was in it.
    fn end_liveness(&self, task_id: &str) {
        let was_live = self.live_task_ids.borrow_mut().shift_remove(task_id);
        if was_live {
            self.live_tasks_changed();
        }
    }

    /// `system/task_notification`: the task's end.
    pub(super) fn handle_task_notification(&self, message: &SDKMessage, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        let task_id = message.str("task_id").unwrap_or_default();
        let summary = message.get("summary");
        let named = {
            let mut agents = self.task_agents.borrow_mut();
            let agent = agents.get_mut(task_id);
            let named = agent.is_some();
            // A foreground task reports `output_file: ""`; an empty string must not overwrite the real path the launch tool_result already gave.
            if let Some(agent) = agent
                && trimmed_string(message.get("output_file")).is_some()
            {
                agent.output_file = message.str("output_file").map(str::to_owned);
            }
            named
        };
        if self.is_suppressed(task_id) {
            // A foreground shell's bookend. It was never on the roster; it does not leave it either.
            return Vec::new();
        }
        self.end_liveness(task_id);
        let completed = message.str("status") == Some("completed");
        let mut events = self.close_in_flight_tools_of(task_id, &raw);
        let outcome = if completed { RuntimeTaskCompletedStatus::Completed } else { RuntimeTaskCompletedStatus::Stopped };
        events.extend(self.settle_workflow_members(task_id, outcome, &raw));
        let exit_code = parse_background_shell_exit_code(summary);
        if named {
            // The item settles BEFORE the task row: ingestion flushes the item's tool-output buffer on `item.completed`, so anything the
            // session drained out of the output file must already be behind it.
            let status =
                if completed && matches!(exit_code, None | Some(0)) { RuntimeItemStatus::Completed } else { RuntimeItemStatus::Failed };
            events.extend(self.close_background_shell_item(task_id, ShellItemEnd { status, detail: None, exit_code, raw: raw.clone() }));
            self.stop_shell_tail(task_id);
        }
        let linkage = self.task_linkage_for(task_id);
        let base = self.task_base(linkage.agent_id.clone(), raw);
        let payload = TaskCompletedPayload {
            linkage,
            summary: summary.and_then(Value::as_str).map(str::to_owned),
            // A task's own total is never the thread's context size, as for `task_progress`.
            usage: normalize_task_usage(message.get("usage")),
            exit_code,
            ..TaskCompletedPayload::new(task_id, message.str("status").and_then(RuntimeTaskCompletedStatus::from_name).unwrap_or(outcome))
        };
        events.push(RuntimeEvent::new(base, RuntimeEventBody::TaskCompleted(payload)));
        events
    }

    /// `system/background_tasks_changed`, a **level** signal: the whole live background set, re-sent whenever membership changes. Deliberately
    /// NOT correlated with the `task_started`/`task_notification` edges (fixtures README observation 18): closing the task here wrote a "Task
    /// stopped" row a moment before the real "Task completed", and the roster fold keeps the FIRST terminal status. It names a task before its
    /// start edge and clears liveness promptly; neither is a roster event. The only events it returns are the held nested frames of a subagent it
    /// names first.
    pub(super) fn handle_background_tasks_changed(&self, message: &SDKMessage) -> Result<Vec<RuntimeEvent>> {
        let tasks = json::get_array(message, &["tasks"]).ok_or_else(|| Error::type_error("message.tasks is not iterable"))?;
        let mut present = IndexSet::new();
        for task in tasks {
            let task_id = json::get_str(holder(Some(task), "task_id")?, &["task_id"]).unwrap_or_default();
            present.insert(task_id);
            let mut agents = self.task_agents.borrow_mut();
            let agent = agents
                .entry(task_id.to_owned())
                .or_insert_with(|| TaskAgentState { task_id: task_id.to_owned(), ..Default::default() });
            let text = |key: &str| json::non_empty(json::get_str(task, &[key])).map(str::to_owned);
            if let Some(description) = text("description") {
                agent.description = Some(description);
            }
            if let Some(task_type) = text("task_type") {
                agent.task_type = Some(task_type);
            }
        }

        let changed = {
            let agents = self.task_agents.borrow();
            let mut live = self.live_task_ids.borrow_mut();
            let before = live.len();
            // Only background work is described by this snapshot; a subagent that is absent from it is not finished.
            live.retain(|task_id| {
                let task_type = agents.get(task_id).and_then(|agent| agent.task_type.as_deref());
                present.contains(task_id.as_str()) || !task_type.is_some_and(is_background_task_type)
            });
            live.len() != before
        };
        if changed {
            self.live_tasks_changed();
        }
        Ok(self.flush_pending_nested())
    }

    /// A task's terminal edge closes whatever of its own calls is still open, `failed`, each on its own turn, BEFORE the task's row: a running
    /// state never outlives its owner.
    pub(super) fn close_in_flight_tools_of<'a>(&self, task_id: &str, raw: impl Into<Option<&'a RuntimeEventRaw>>) -> Vec<RuntimeEvent> {
        let raw = raw.into();
        let open: Vec<_> = {
            let mut tools = self.in_flight_tools.borrow_mut();
            let keys: Vec<i64> =
                tools.iter().filter(|(_, tool)| tool.agent_id.as_deref() == Some(task_id)).map(|(index, _)| *index).collect();
            keys.iter().filter_map(|index| tools.shift_remove(index)).collect()
        };
        open.iter().map(|tool| self.forced_tool_completion(tool, RuntimeItemStatus::Failed, raw.cloned())).collect()
    }

    /// A subagent this adapter put on the roster, never a shell or a suppressed task.
    pub(super) fn is_surfaced_subagent(&self, task_id: &str) -> bool {
        let agents = self.task_agents.borrow();
        agents.get(task_id).is_some_and(|agent| agent.surfaced && agent.task_type.as_deref() == Some("local_agent"))
    }

    /// The identity every row of a task repeats; empty for a task nobody named.
    pub(super) fn task_linkage_for(&self, task_id: &str) -> TaskAgentLinkage {
        let agents = self.task_agents.borrow();
        let Some(agent) = agents.get(task_id) else {
            return TaskAgentLinkage::default();
        };
        TaskAgentLinkage {
            task_type: agent.task_type.clone(),
            agent_id: agent.owning_agent_id.clone(),
            title: agent.description.clone(),
            role: agent.subagent_type.clone(),
            model: agent.model.clone(),
            effort: agent.effort.clone(),
            tool_use_id: agent.tool_use_id.clone(),
            workflow_name: agent.workflow_name.clone(),
            phases: agent.phases.clone(),
            run_handles: agent.run_handles.clone(),
            output_file: agent.output_file.clone(),
            ..Default::default()
        }
    }
}

#[cfg(test)]
#[path = "../normalize_tasks_test.rs"]
mod normalize_tasks_test;
