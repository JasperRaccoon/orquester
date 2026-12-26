//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 233-249, 2648-2827): the model and the interaction mode of a turn, the
//! session's catalog and skills, and the user message.
use super::ClaudeSession;
use orq_agent_host_boxes_1::agent_host::adapter::SessionCatalog;
use rt::Promise;
use std::rc::Rc;

impl ClaudeSession {
    /// What this session loaded, for the composer (`AgentAdapter::session_catalog`): its initialization commands (plus the host's `/compact`) and
    /// the skills a send dispatches. `None` before the handshake answered or once the session is gone.
    pub fn catalog(self: &Rc<Self>) -> Promise<Option<SessionCatalog>> {
        todo!()
    }
}
