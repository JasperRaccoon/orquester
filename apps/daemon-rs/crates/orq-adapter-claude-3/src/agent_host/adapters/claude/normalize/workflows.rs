//! `normalize.ts` 3132–3478: the `Workflow` tool's runs (§4.2 task linkage, §7.6).
use super::ClaudeNormalizer;
use super::state::{FoundWorkflowMember, SharedWorkflowMember, WorkflowRunState};
use orq_adapter_claude_2::agent_host::adapters::claude::workflow::WorkflowAgentEntry;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    RuntimeEvent, RuntimeEventRaw, RuntimeTaskCompletedStatus, TaskAgentLinkage, TaskWorkflowPhase,
};
use rt::json::{Map, Value};
use std::rc::Rc;

impl ClaudeNormalizer {
    /// Keep a coordinator's phases for its linkage. A snapshot for a run this session never saw start (an adopted run after a resume) still names
    /// a workflow, so the coordinator is remembered as one.
    pub(super) fn note_workflow_phases(&self, task_id: &str, phases: Vec<TaskWorkflowPhase>, summary: Option<&Value>) {
        todo!()
    }

    /// A member row's run and slot, or `None` for any other id.
    pub(super) fn workflow_member_of(&self, task_id: &str) -> Option<FoundWorkflowMember> {
        todo!()
    }

    /// The run of a coordinator, made when it is new.
    fn workflow_run(&self, coordinator_task_id: &str) -> Rc<WorkflowRunState> {
        todo!()
    }

    /// The linkage every row of one member repeats (§4.2). No `workflowName`: the client reads that as "this row IS a workflow".
    fn workflow_member_linkage(&self, coordinator_task_id: &str, entry: &WorkflowAgentEntry) -> TaskAgentLinkage {
        todo!()
    }

    /// One snapshot's member rows. Each slot gets a `task.started` for every attempt (its prompt heads that attempt in the drill-in), then a
    /// `task.progress` carrying its state whenever something about it changed, and one `task.completed` once the attempt is over. Unchanged slots
    /// write nothing. As in TS, one slot's rows of one snapshot share ONE envelope, event id included.
    pub(super) fn workflow_member_events(
        &self,
        coordinator_task_id: &str,
        entries: &[WorkflowAgentEntry],
        raw: &RuntimeEventRaw,
    ) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Hand an attempt's transcript to the session once both halves are known: the attempt's id (a snapshot) and the run's directory (the tool's
    /// result). Either may arrive first.
    fn tail_workflow_agent(&self, coordinator_task_id: &str, member: &SharedWorkflowMember) {
        todo!()
    }

    /// The run is over: every member still open ends with it (`outcome` is completed or stopped), ahead of the coordinator's own row, so no member
    /// reads as working, nor counts as live work, after its run.
    pub(super) fn settle_workflow_members(
        &self,
        coordinator_task_id: &str,
        outcome: RuntimeTaskCompletedStatus,
        raw: &RuntimeEventRaw,
    ) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The `Workflow` tool's result names the run's task and where the CLI writes it. The handles ride every later coordinator row; a coordinator
    /// already on the roster gets them on a `task.updated` of their own.
    pub(super) fn note_workflow_launch(&self, result: Option<&Map<String, Value>>) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// A workflow agent's transcript records, as the session read them from its attempt's file: its calls, their results, its prose and its
    /// thinking, every one owned by the member's row. Its first `user` record is the prompt (`task.started` carries it) and attachments are the
    /// CLI's context, so neither is an item. A record already projected is skipped, so a re-read never repeats one.
    pub fn workflow_agent_records(&self, member_task_id: &str, records: &[Value]) -> Vec<RuntimeEvent> {
        todo!()
    }
}
