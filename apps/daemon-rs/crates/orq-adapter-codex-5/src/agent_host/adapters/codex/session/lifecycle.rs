//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 214-242, 575-722, 1645-1665, 2817-2915, 3037-3092, 3352-3382): the start,
//! the stop, the exit, stderr, and the emit and deadline plumbing.
use super::CodexSession;
use orq_api_agent_chat_13::api_pkg::agent_chat::ProviderSession;
use rt::{Promise, Result};
use std::rc::Rc;

const HOST_CLIENT_VERSION: &str = "1";

impl CodexSession {
    /// Spawn the child, handshake, then `thread/resume` or `thread/start`.
    ///
    /// Every wait here is bounded and an expired deadline KILLS the child rather than leaving the thread `starting` forever (§3.1).
    pub fn start(self: &Rc<Self>) -> Promise<Result<ProviderSession>> {
        todo!()
    }

    /// Stop the session on purpose. Settles everything first (§4.1), then waits for the child's end. Idempotent: every call shares the first's
    /// promise. Never fails.
    pub fn stop(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }
}
