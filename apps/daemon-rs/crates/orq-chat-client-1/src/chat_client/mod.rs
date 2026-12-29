//! Port of apps/daemon/src/chat-client/index.ts
//!
//! Shared `DaemonApi` helpers for workflows and MCP, preserving the daemon route gates.
use orq_mcp_6::mcp::daemon_api::{InjectDaemonApi, InjectDaemonApiOptions};
use std::rc::Rc;

pub use orq_agent_chat_2::agent_chat::activity_ladder::resolve_chat_activity;
pub use orq_mcp_1::mcp::errors::{ToolError, expect_ok};
pub use orq_mcp_3::mcp::agents::{AgentView, find_agent, load_agents, resolve_model_selection, validate_account_id};
pub use orq_mcp_4::mcp::reads::{list_sessions, read_thread, send_command};
pub use orq_mcp_5::mcp::wait::{TurnBaseline, turn_baseline};
pub use orq_mcp_6::mcp::daemon_api::DaemonApi;

// The argument and result types of the functions above (object literals and inferred types in TS).
pub use orq_agent_chat_2::agent_chat::activity_ladder::{ChatActivityResolution, ChatActivityRung};
pub use orq_mcp_3::mcp::agents::{LoadAgentsOptions, ModelSelectionInput, ResolvedSelection};
pub use orq_mcp_4::mcp::reads::{SendCommandName, SendCommandOptions};

/// [`create_internal_daemon_api`]'s options; an `authorization` is not sent.
pub type InternalDaemonApiOptions = InjectDaemonApiOptions;

/// The daemon's own client of itself: an [`InjectDaemonApi`] that sends NO authorization header. It must be bound to the always-on
/// unix-socket app: the HTTP app is hot-reloadable and goes stale, and would answer every call 401 without a bearer anyway. The unix app
/// is built after the services, so the engine receives this late (`workflows.attach_api(api)`).
pub fn create_internal_daemon_api(opts: InternalDaemonApiOptions) -> Rc<InjectDaemonApi> {
    InjectDaemonApi::new(InjectDaemonApiOptions { authorization: None, ..opts })
}

#[cfg(test)]
#[path = "mod_test.rs"]
mod mod_test;
