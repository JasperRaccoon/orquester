//! `normalize.ts` 3132–3478: the `Workflow` tool's runs (task linkage).
use super::events::EventExtra;
use super::state::{FoundWorkflowMember, SharedWorkflowMember, TaskAgentState, WorkflowMemberState, WorkflowRunState};
use super::{ClaudeNormalizer, WorkflowAgentChange};
use claude_sdk::SDKMessage;
use indexmap::IndexSet;
use orq_adapter_claude_1::agent_host::adapters::claude::classify::trimmed_string;
use orq_adapter_claude_2::agent_host::adapters::claude::workflow::{
    WORKFLOW_MEMBER_TASK_TYPE, WORKFLOW_TASK_TYPE, WorkflowAgentEntry, is_terminal_task_status, parse_workflow_launch,
    workflow_agent_fingerprint, workflow_agent_status, workflow_member_task_id,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    RuntimeEvent, RuntimeEventBody, RuntimeEventRaw, RuntimeTaskCompletedStatus, RuntimeTaskStatus, RuntimeTaskUsage, TaskAgentLinkage,
    TaskCompletedPayload, TaskProgressPayload, TaskRunHandles, TaskStartedPayload, TaskUpdatedPayload, TaskWorkflowPhase,
};
use rt::json::{self, Map, Value};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

impl ClaudeNormalizer {
    fn workflow_agent_changed(&self, change: WorkflowAgentChange) {
        if let Some(on_workflow_agent) = &self.options.on_workflow_agent {
            on_workflow_agent(change);
        }
    }

    /// Keep a coordinator's phases for its linkage. A snapshot for a run this session never saw start (an adopted run after a resume) still names
    /// a workflow, so the coordinator is remembered as one.
    pub(super) fn note_workflow_phases(&self, task_id: &str, phases: Vec<TaskWorkflowPhase>, summary: Option<&Value>) {
        let mut agents = self.task_agents.borrow_mut();
        let agent = agents.entry(task_id.to_owned()).or_insert_with(|| TaskAgentState {
            task_id: task_id.to_owned(),
            task_type: Some(WORKFLOW_TASK_TYPE.to_owned()),
            description: trimmed_string(summary),
            ..Default::default()
        });
        if !phases.is_empty() {
            agent.phases = Some(phases);
        }
    }

    /// A member row's run and slot, or `None` for any other id.
    pub(super) fn workflow_member_of(&self, task_id: &str) -> Option<FoundWorkflowMember> {
        let (coordinator_task_id, slot) = task_id.rsplit_once(":wf:")?;
        let run = self.workflow_runs.borrow().get(coordinator_task_id)?.clone();
        let member = run.members.borrow().get(&rt::num::safe_int(rt::num::number(slot))?)?.clone();
        Some(FoundWorkflowMember { run, member, coordinator_task_id: coordinator_task_id.to_owned() })
    }

    /// The run of a coordinator, made when it is new.
    fn workflow_run(&self, coordinator_task_id: &str) -> Rc<WorkflowRunState> {
        self.workflow_runs.borrow_mut().entry(coordinator_task_id.to_owned()).or_default().clone()
    }

    /// The linkage every row of one member repeats. No `workflowName`: the client reads that as "this row IS a workflow".
    fn workflow_member_linkage(&self, coordinator_task_id: &str, entry: &WorkflowAgentEntry) -> TaskAgentLinkage {
        TaskAgentLinkage {
            task_type: Some(WORKFLOW_MEMBER_TASK_TYPE.to_owned()),
            title: Some(entry.label.clone()),
            parent_agent_id: Some(coordinator_task_id.to_owned()),
            agent_index: Some(entry.index),
            phase_index: entry.phase_index,
            phase_title: entry.phase_title.clone(),
            attempt: entry.attempt,
            model: entry.model.clone(),
            // Roster rows, never the parent's timeline: the coordinator's spawn row already stands for the whole run there.
            timeline_bypass: Some(true),
            ..Default::default()
        }
    }

    /// One snapshot's member rows. Each slot gets a `task.started` for every attempt (its prompt heads that attempt in the drill-in), then a
    /// `task.progress` carrying its state whenever something about it changed, and one `task.completed` once the attempt is over. Unchanged slots
    /// write nothing.
    pub(super) fn workflow_member_events(
        &self,
        coordinator_task_id: &str,
        entries: &[WorkflowAgentEntry],
        raw: &RuntimeEventRaw,
    ) -> Vec<RuntimeEvent> {
        let run = self.workflow_run(coordinator_task_id);
        if run.settled.get() {
            return Vec::new();
        }
        let mut events = Vec::new();
        for entry in entries {
            let fingerprint = workflow_agent_fingerprint(entry);
            let status = workflow_agent_status(entry);
            let task_id = workflow_member_task_id(coordinator_task_id, entry.index);
            let member = run.members.borrow_mut().entry(entry.index).or_insert_with(|| {
                Rc::new(RefCell::new(WorkflowMemberState {
                    task_id: task_id.clone(),
                    entry: entry.clone(),
                    fingerprint: String::new(),
                    started_attempt: None,
                    settled: false,
                    projected: IndexSet::new(),
                }))
            }).clone();
            // A fingerprint is never empty, so a new member never matches.
            if member.borrow().fingerprint == fingerprint {
                continue;
            }

            let linkage = self.workflow_member_linkage(coordinator_task_id, entry);
            // Built per row: a row's event id is its key in the thread, so two rows that shared one would replace each other.
            let base = || self.active_base(Some(raw.clone()));
            let attempt = entry.attempt.unwrap_or(1);
            let launched = {
                let mut member = member.borrow_mut();
                member.entry = entry.clone();
                member.fingerprint = fingerprint;
                // A new attempt, or a slot running again after it settled, from a CLI that did not count the attempt, is a new launch.
                let launched = member.started_attempt.is_none_or(|started| attempt > started)
                    || (member.settled && !is_terminal_task_status(status));
                if launched {
                    member.started_attempt = Some(attempt);
                    member.settled = false;
                }
                launched
            };
            if launched {
                // Its tail stopped when it settled: an attempt's file is read again (records already projected are skipped).
                if let Some(agent_id) = &entry.agent_id {
                    run.tailed.borrow_mut().shift_remove(agent_id);
                }
                let payload = TaskStartedPayload {
                    linkage: linkage.clone(),
                    task_id: task_id.clone(),
                    description: Some(entry.label.clone()),
                    is_backgrounded: None,
                    prompt: entry.prompt_preview.clone(),
                };
                events.push(RuntimeEvent::new(base(), RuntimeEventBody::TaskStarted(payload)));
            }
            self.tail_workflow_agent(coordinator_task_id, &member);

            let usage = entry.tokens.map(|total_tokens| RuntimeTaskUsage {
                total_tokens,
                tool_uses: entry.tool_calls,
                duration_ms: entry.duration_ms,
                ..Default::default()
            });
            if is_terminal_task_status(status) {
                if std::mem::replace(&mut member.borrow_mut().settled, true) {
                    continue;
                }
                // The session read its transcript up before this frame: it is done.
                self.workflow_agent_changed(WorkflowAgentChange::Untail {
                    coordinator_task_id: coordinator_task_id.to_owned(),
                    member_task_id: task_id.clone(),
                });
                events.extend(self.close_in_flight_tools_of(&task_id, raw));
                let (outcome, summary) = match status {
                    RuntimeTaskStatus::Completed => (RuntimeTaskCompletedStatus::Completed, &entry.result_preview),
                    RuntimeTaskStatus::Failed => (RuntimeTaskCompletedStatus::Failed, &entry.error),
                    _ => (RuntimeTaskCompletedStatus::Stopped, &entry.error),
                };
                let payload =
                    TaskCompletedPayload { linkage, summary: summary.clone(), usage, ..TaskCompletedPayload::new(task_id, outcome) };
                events.push(RuntimeEvent::new(base(), RuntimeEventBody::TaskCompleted(payload)));
                continue;
            }
            let payload = TaskProgressPayload {
                linkage,
                task_id,
                description: entry.label.clone(),
                summary: entry.last_tool_summary.clone(),
                last_tool_name: entry.last_tool_name.clone(),
                usage,
                status: Some(status),
                error: entry.error.clone(),
            };
            events.push(RuntimeEvent::new(base(), RuntimeEventBody::TaskProgress(payload)));
        }
        events
    }

    /// Hand an attempt's transcript to the session once both halves are known: the attempt's id (a snapshot) and the run's directory (the tool's
    /// result). Either may arrive first.
    fn tail_workflow_agent(&self, coordinator_task_id: &str, member: &SharedWorkflowMember) {
        let (agent_id, member_task_id) = {
            let member = member.borrow();
            (member.entry.agent_id.clone(), member.task_id.clone())
        };
        let transcript_dir = {
            let agents = self.task_agents.borrow();
            agents.get(coordinator_task_id).and_then(|agent| agent.run_handles.as_ref()?.transcript_dir.clone())
        };
        let (Some(agent_id), Some(transcript_dir)) = (agent_id, transcript_dir) else {
            return;
        };
        if !self.workflow_run(coordinator_task_id).tailed.borrow_mut().insert(agent_id.clone()) {
            return;
        }
        self.workflow_agent_changed(WorkflowAgentChange::Tail {
            coordinator_task_id: coordinator_task_id.to_owned(),
            member_task_id,
            transcript_path: format!("{}/agent-{agent_id}.jsonl", transcript_dir.trim_end_matches('/')),
        });
    }

    /// The run is over: every member still open ends with it (`outcome` is completed or stopped), ahead of the coordinator's own row, so no member
    /// reads as working, nor counts as live work, after its run.
    pub(super) fn settle_workflow_members(
        &self,
        coordinator_task_id: &str,
        outcome: RuntimeTaskCompletedStatus,
        raw: &RuntimeEventRaw,
    ) -> Vec<RuntimeEvent> {
        let Some(run) = self.workflow_runs.borrow().get(coordinator_task_id).cloned() else {
            return Vec::new();
        };
        run.settled.set(true);
        let mut events = Vec::new();
        let members: Vec<SharedWorkflowMember> = run.members.borrow().values().cloned().collect();
        for member in members {
            let (task_id, entry) = {
                let mut member = member.borrow_mut();
                // Its transcript is not read any more (the tail stops below).
                member.projected.clear();
                if std::mem::replace(&mut member.settled, true) {
                    continue;
                }
                (member.task_id.clone(), member.entry.clone())
            };
            events.extend(self.close_in_flight_tools_of(&task_id, raw));
            let base = self.active_base(Some(raw.clone()));
            let linkage = self.workflow_member_linkage(coordinator_task_id, &entry);
            let payload = TaskCompletedPayload { linkage, ..TaskCompletedPayload::new(task_id, outcome) };
            events.push(RuntimeEvent::new(base, RuntimeEventBody::TaskCompleted(payload)));
        }
        self.workflow_agent_changed(WorkflowAgentChange::Stop { coordinator_task_id: coordinator_task_id.to_owned() });
        events
    }

    /// The `Workflow` tool's result names the run's task and where the CLI writes it. The handles ride every later coordinator row; a coordinator
    /// already on the roster gets them on a `task.updated` of their own.
    pub(super) fn note_workflow_launch(&self, result: Option<&Map<String, Value>>) -> Vec<RuntimeEvent> {
        let Some(launch) = parse_workflow_launch(result).filter(|launch| launch.run_handles != TaskRunHandles::default()) else {
            return Vec::new();
        };
        let task_id = launch.task_id;
        let surfaced = {
            let mut agents = self.task_agents.borrow_mut();
            let agent = agents.entry(task_id.clone()).or_insert_with(|| TaskAgentState {
                task_id: task_id.clone(),
                task_type: Some(WORKFLOW_TASK_TYPE.to_owned()),
                ..Default::default()
            });
            let known = agent.run_handles.take().unwrap_or_default();
            agent.run_handles = Some(TaskRunHandles {
                run_id: launch.run_handles.run_id.or(known.run_id),
                script_path: launch.run_handles.script_path.or(known.script_path),
                transcript_dir: launch.run_handles.transcript_dir.or(known.transcript_dir),
                session_url: launch.run_handles.session_url.or(known.session_url),
                origin: rt::Origin::new(),
            });
            agent.surfaced
        };
        let run = self.workflow_runs.borrow().get(&task_id).cloned();
        let members: Vec<SharedWorkflowMember> = run.map(|run| run.members.borrow().values().cloned().collect()).unwrap_or_default();
        for member in &members {
            self.tail_workflow_agent(&task_id, member);
        }
        if !surfaced {
            return Vec::new();
        }
        let linkage = self.task_linkage_for(&task_id);
        let base = self.base(EventExtra { turn_id: self.active_turn_id(), agent_id: linkage.agent_id.clone(), ..Default::default() });
        let payload = TaskUpdatedPayload { linkage, task_id, ..Default::default() };
        vec![RuntimeEvent::new(base, RuntimeEventBody::TaskUpdated(payload))]
    }

    /// A workflow agent's transcript records, as the session read them from its attempt's file: its calls, their results, its prose and its
    /// thinking, every one owned by the member's row. Its first `user` record is the prompt (`task.started` carries it) and attachments are the
    /// CLI's context, so neither is an item. A record already projected is skipped, so a re-read never repeats one.
    pub fn workflow_agent_records(&self, member_task_id: &str, records: &[Value]) -> Vec<RuntimeEvent> {
        let Some(FoundWorkflowMember { member, coordinator_task_id, .. }) = self.workflow_member_of(member_task_id) else {
            return Vec::new();
        };
        let parent_tool_use_id = {
            let agents = self.task_agents.borrow();
            agents.get(&coordinator_task_id).and_then(|agent| agent.tool_use_id.clone()).unwrap_or(coordinator_task_id)
        };
        let mut events = Vec::new();
        for record in records {
            let kind = match json::get_str(record, &["type"]) {
                Some(kind @ ("assistant" | "user")) if record.get("isMeta") != Some(&Value::Bool(true)) => kind,
                _ => continue,
            };
            let uuid = json::get_str(record, &["uuid"]);
            if let Some(uuid) = uuid
                && !member.borrow_mut().projected.insert(uuid.to_owned())
            {
                continue;
            }
            let mut frame = json!({ "type": kind });
            if let Some(message) = record.get("message") {
                frame["message"] = message.clone();
            }
            frame["parent_tool_use_id"] = json!(parent_tool_use_id);
            frame["uuid"] = json!(uuid.map_or_else(|| self.ids.uuid(), str::to_owned));
            frame["session_id"] = json!(self.provider_session_id().unwrap_or_default());
            let frame = SDKMessage::new(frame);
            if kind == "assistant" {
                events.extend(self.nested_assistant_events(&frame, &parent_tool_use_id, Some(member_task_id)));
            } else {
                events.extend(self.tool_result_events(&frame, Some(member_task_id), true));
            }
        }
        events
    }

    /// Close what an ended member's transcript left unanswered, once the session has read it up: records that come after the member's end open
    /// calls that its `task.completed` no longer closes.
    pub fn close_workflow_agent_calls(&self, member_task_id: &str) -> Vec<RuntimeEvent> {
        match self.workflow_member_of(member_task_id) {
            Some(found) if found.member.borrow().settled => self.close_in_flight_tools_of(member_task_id, None),
            _ => Vec::new(),
        }
    }
}
