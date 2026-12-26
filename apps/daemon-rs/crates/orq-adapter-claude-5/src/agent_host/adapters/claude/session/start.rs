//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 498-783, 1555-1566): the launch, the handshake, the context meter and the
//! CLI's stderr.
use super::ClaudeSession;
use orq_api_agent_chat_13::api_pkg::agent_chat::ProviderSession;
use rt::{Promise, Result};
use std::rc::Rc;

impl ClaudeSession {
    /// Build the options, start the CLI and wait (bounded) for its handshake. Called once. On a failure the session is closed, its
    /// `session.exited` is out and `on_closed` has run.
    pub fn start(self: &Rc<Self>) -> Promise<Result<ProviderSession>> {
        todo!()
    }
}
