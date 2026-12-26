//! Port of apps/daemon/src/boxes/service/mcp-run-in-box.ts
//!
//! "Run in box" for the agents' own MCP servers (Agent config, Global; spec 2026-10-19 §8.4): `box_routes::MCP_RUN_IN_BOX`. The servers are the ones
//! Agent config lists for Claude, Codex and Grok (their config files stay the only source of truth); the switch lives in `box-mcp.json`
//! (`config_pkg::box_mcp`), which the agent host reads at every box chat launch. A server without the switch runs on the host behind
//! `orq-agent mcp-bridge`.
//!
//! GET is a read; PUT is refused while the plugin is off, like the plugin's other writes.
use fastify::Fastify;
use orq_api_5::api_pkg::AgentProfileAgentId;
use rt::console::Logger;
use rt::{LocalBoxFuture, Result};
use serde_json::Value;
use std::rc::Rc;

/// The agents whose chats run in boxes (OpenCode has no box support).
const BOX_MCP_AGENTS: &[AgentProfileAgentId] = &[AgentProfileAgentId::Claude, AgentProfileAgentId::Codex, AgentProfileAgentId::Grok];
const MAX_NAME: usize = 256;

/// An item of a [`BoxMcpAgentSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxMcpAgentItem {
    /// The MCP servers are the `mcp` items.
    pub kind: String,
    pub name: String,
}

/// What is read of Agent config's view of one agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxMcpAgentSnapshot {
    pub installed: bool,
    pub items: Vec<BoxMcpAgentItem>,
}

/// What [`register_box_mcp_run_in_box_routes`] uses.
#[derive(Clone)]
pub struct BoxMcpRunInBoxDeps {
    /// `<appdir>/daemon/box-mcp.json` (`box_mcp_settings_path`).
    pub file: String,
    /// Agent config's view of one agent (`AgentProfileService::snapshot`).
    pub snapshot: Rc<dyn Fn(AgentProfileAgentId) -> LocalBoxFuture<'static, Result<BoxMcpAgentSnapshot>>>,
    /// Atomic JSON write (the daemon's `write_json_file`): `(file, value)`.
    pub write_json: Rc<dyn Fn(String, Value) -> LocalBoxFuture<'static, Result<()>>>,
    pub enabled: Rc<dyn Fn() -> bool>,
    pub logger: Option<Rc<dyn Logger>>,
}

/// GET and PUT `box_routes::MCP_RUN_IN_BOX`.
pub fn register_box_mcp_run_in_box_routes(app: &Fastify, deps: BoxMcpRunInBoxDeps) {
    todo!()
}
