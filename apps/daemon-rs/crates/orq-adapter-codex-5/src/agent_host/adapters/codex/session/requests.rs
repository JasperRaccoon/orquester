//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 1044-1069, 2342-2809, 3162-3260, 3448-3659): the server→client
//! requests, their cards, and every way a card is settled.
use super::CodexSession;
use orq_api_agent_chat_13::api_pkg::agent_chat::ApprovalDecision;
use serde_json::{Map, Value};

impl CodexSession {
    /// Answer one parked approval. Unknown ids are ignored, never an error.
    pub fn respond_to_approval(&self, request_id: &str, decision: ApprovalDecision) {
        todo!()
    }

    /// Answer one parked question, by question id. Unknown ids are ignored, never an error.
    pub fn respond_to_user_input(&self, request_id: &str, answers: Map<String, Value>) {
        todo!()
    }
}
