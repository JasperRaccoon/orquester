//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 126-131, 251-278, 1728-1761, 1771-2139, 3026-3030): the approval surface
//! (`canUseTool`), questions, the resume dialog, and their answers.
use super::ClaudeSession;
use orq_agent_host_boxes_1::agent_host::adapter::ApprovalResponseOptions;
use orq_api_agent_chat_13::api_pkg::agent_chat::ApprovalDecision;
use rt::Result;
use serde_json::{Map, Value};

/// The fixed message `ExitPlanMode` is always denied with: the plan is a client-owned card, never the SDK's gate (§4.5).
const EXIT_PLAN_MODE_DENY_MESSAGE: &str =
    "The client captured your proposed plan. Stop here and wait for the user's feedback or implementation request in a later turn.";

impl ClaudeSession {
    /// Settle an approval card. Fails when no such card is open.
    pub fn respond_to_approval(&self, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) -> Result<()> {
        todo!()
    }

    /// Settle a question card with its answers. Fails when no such card is open.
    pub fn respond_to_user_input(&self, request_id: &str, answers: Map<String, Value>) -> Result<()> {
        todo!()
    }
}
