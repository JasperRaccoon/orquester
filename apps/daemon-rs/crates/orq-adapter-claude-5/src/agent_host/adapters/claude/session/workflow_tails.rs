//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 152-157, 1062-1209): workflow agents' transcripts, tailed (§4.5).
use super::ClaudeSession;
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::WorkflowAgentChange;
use std::rc::Rc;

/// A drain of one workflow's transcripts reads at most this many chunks per agent before the frame that settles it is handled (16 MiB), so an
/// agent still writing cannot hold the message loop open.
const WORKFLOW_TAIL_DRAIN_MAX_READS: i64 = 64;

impl ClaudeSession {
    pub(super) fn on_workflow_agent(self: &Rc<Self>, change: WorkflowAgentChange) {
        todo!()
    }
}
