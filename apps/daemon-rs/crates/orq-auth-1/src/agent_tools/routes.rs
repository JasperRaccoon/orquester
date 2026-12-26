//! Port of apps/daemon/src/agent-tools/routes.ts
//!
//! Agent tools routes (unified MCP design 2026-10-15 §9.6), both transports; remote HTTP's bearer hook guards them like every `/api` route:
//!
//! - `GET /api/agent-tools` → `AgentToolsResponse` (Settings › Agent tools: the grants);
//! - `DELETE /api/agent-tools/grants[?threadId=]` → `RevokeAgentToolGrantsResponse` (Revoke all);
//! - `DELETE /api/agent-tools/grants/:id` → 204 (404 `GRANT_NOT_FOUND`);
//! - `GET agent_chat_routes::agent_tools(id)` → `ThreadAgentToolsResponse` (the Tools chip).
//!
//! There are no toolset settings to write: every chat tool is on in every chat (older builds' `PUT` routes are gone: 404). Every write is the
//! user's: a request carrying an agent or external principal is refused 403 `PERMISSION_DENIED`. Refusals answer `{error: {code, message}}`.
use super::approval_port::AgentToolsRuntime;
use super::service::{AgentToolsService, AgentToolsThreadInfo};
use fastify::Fastify;
use std::rc::Rc;

/// What [`register_agent_tools_routes`] needs.
#[derive(Clone)]
pub struct AgentToolsRouteDeps {
    pub tools: Rc<AgentToolsService>,
    /// The chat's agent, project and workflow-owned trait, or `None` when it is not an open chat.
    pub thread: Rc<dyn Fn(&str) -> Option<AgentToolsThreadInfo>>,
}

/// The agent-tools routes alone.
pub fn register_agent_tools_routes(app: &Fastify, deps: AgentToolsRouteDeps) {
    todo!()
}

/// Every route of the runtime: the approval cards' and agent tools'.
pub fn register_agent_tools_runtime_routes(app: &Fastify, runtime: &Rc<AgentToolsRuntime>) {
    todo!()
}
