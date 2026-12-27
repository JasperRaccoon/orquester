//! Port of packages/api/src/agent-chat/index.ts
//!
//! `@orquester/api/agent-chat`: every wire and domain contract of the agent chat GUI, whichever crate holds it.
//!
//! Import from here to get T3 Code's spelling of every name, including `RuntimeMode` (the permission mode). The root
//! `@orquester/api` barrel re-exports all of this too, except that `RuntimeMode` there stays the pre-existing client-platform
//! type and the permission mode is `AgentRuntimeMode`.

pub mod busy_switch;
pub mod command_output;
pub mod history_cursor;
pub mod principal;
pub mod utf8;

pub use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::*;
pub use orq_api_agent_chat_1::api_pkg::agent_chat::goal::*;
pub use orq_api_agent_chat_8::api_pkg::agent_chat::chat_images::*;
pub use orq_api_agent_chat_6::api_pkg::agent_chat::html_render::*;
pub use orq_api_agent_chat_8::api_pkg::agent_chat::mcp_app::*;
pub use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::*;
pub use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::*;
pub use orq_api_agent_chat_4::api_pkg::agent_chat::thread::*;
pub use orq_api_agent_chat_5::api_pkg::agent_chat::call_anchor::*;
pub use orq_api_agent_chat_12::api_pkg::agent_chat::agent_rows::*;
pub use orq_api_agent_chat_4::api_pkg::agent_chat::compaction::*;
pub use orq_api_agent_chat_4::api_pkg::agent_chat::failure_reason::*;
pub use self::command_output::*;
pub use orq_api_agent_chat_11::api_pkg::agent_chat::wire::*;
pub use orq_api_agent_chat_9::api_pkg::agent_chat::fold::*;
pub use orq_api_4::api_pkg::agent_chat::fold_snapshot::*;
pub use self::history_cursor::*;
pub use orq_api_agent_chat_4::api_pkg::agent_chat::lineage::*;
pub use orq_api_agent_chat_11::api_pkg::agent_chat::delegation::*;
pub use orq_api_4::api_pkg::agent_chat::handoff::*;
pub use orq_api_agent_chat_11::api_pkg::agent_chat::idle_compaction::*;
pub use orq_api_agent_chat_9::api_pkg::agent_chat::message_liveness::*;
pub use orq_api_agent_chat_5::api_pkg::agent_chat::open_work::*;
pub use orq_api_agent_chat_4::api_pkg::agent_chat::interaction_mode::*;
pub use orq_api_agent_chat_6::api_pkg::agent_chat::pending::*;
pub use orq_api_agent_chat_1::api_pkg::agent_chat::plan::*;
pub use orq_api_agent_chat_1::api_pkg::agent_chat::prompts::*;
pub use orq_api_agent_chat_4::api_pkg::agent_chat::re_emitted::*;
pub use orq_api_agent_chat_7::api_pkg::agent_chat::roster::*;
pub use orq_api_agent_chat_3::api_pkg::agent_chat::scheduled_prompts::*;
pub use orq_api_agent_chat_8::api_pkg::agent_chat::slim::*;
pub use orq_api_1::api_pkg::agent_chat::session_tools::*;
pub use orq_api_agent_chat_10::api_pkg::agent_chat::secret_requests::*;
pub use orq_api_agent_chat_10::api_pkg::agent_chat::tool_approvals::*;
pub use orq_api_agent_chat_3::api_pkg::agent_chat::model_selection::*;
pub use self::principal::*;
pub use orq_api_agent_chat_10::api_pkg::agent_chat::thread_head::*;
pub use orq_api_agent_chat_5::api_pkg::agent_chat::thread_tools::*;
pub use orq_api_agent_chat_9::api_pkg::agent_chat::turn_state::*;
pub use orq_api_agent_chat_9::api_pkg::agent_chat::turns::*;
pub use orq_api_agent_chat_11::api_pkg::agent_chat::usage_limit::*;
pub use self::busy_switch::*;
pub use self::utf8::*;

// TS writes this literal inline twice, so two modules name an enum for it: the pending request's keeps the name here, and the
// `user-input.requested` runtime event's has an alias.
pub use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::UserInputResponseMode as RuntimeUserInputResponseMode;
pub use orq_api_agent_chat_4::api_pkg::agent_chat::thread::UserInputResponseMode;

#[cfg(test)]
#[path = "contracts_test.rs"]
mod contracts_test;
