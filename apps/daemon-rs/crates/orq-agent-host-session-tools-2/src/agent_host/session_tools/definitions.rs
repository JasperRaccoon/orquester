//! Port of apps/daemon/src/agent-host/session-tools/definitions.ts
//!
//! The static chat catalog as the in-chat `orquester` server lists it (unified MCP design 2026-10-15 §9.4): every
//! `catalog_for(Chat)` tool serialised ONCE through the MCP SDK's own `tools/list` (a real client over an in-memory transport:
//! exactly what a provider receives, and what the registry test measures the byte budgets on), keyed by name. A thread's provider
//! session advertises the subset its manifest names; a name the catalog no longer serves falls back to the frozen legacy
//! definitions (`legacy_definitions.rs`) an older daemon still runs. No handler ever runs here.
use indexmap::{IndexMap, IndexSet};
use mcp_sdk::types::Tool;
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use rt::Result;
use std::rc::Rc;

/// Claude Code's per-tool `_meta` key: a tool it never defers behind tool search.
pub const ALWAYS_LOAD_META: &str = "anthropic/alwaysLoad";

/// One tool as the host advertises it, and the result keys it masks.
#[derive(Clone, Debug)]
pub struct AdvertisedTool {
    pub entry: Tool,
    /// Empty: none.
    pub secret_result_keys: Vec<String>,
}

/// `tools/list` of `tools` through a real client, in order, without the bytes that tell a model nothing. Fails on a tool the SDK
/// refuses.
pub async fn serialize_chat_tools(tools: &[AnyOrquesterTool]) -> Result<Vec<Tool>> {
    todo!()
}

/// Every tool the host can advertise: the catalog's chat tools, then the legacy names it lacks.
#[derive(Clone, Debug)]
pub struct ChatToolDefinitions {
    pub by_name: IndexMap<String, AdvertisedTool>,
    /// The catalog's chat tools, in catalog order (the fallback set reads it).
    pub catalog_names: Vec<String>,
    /// The frozen legacy names, in their old order.
    pub legacy_names: Vec<String>,
}

/// Build the definitions from `tools` (`None`: the static catalog's chat tools). `rt::spawn` of it is a host's `definitions` option.
pub async fn build_chat_tool_definitions(tools: Option<Rc<[AnyOrquesterTool]>>) -> Result<Rc<ChatToolDefinitions>> {
    todo!()
}

/// Every name the host may ever advertise: the names of `tools` (`None`: the static catalog's chat tools), then the legacy ones.
pub fn known_session_tool_names(tools: Option<&[AnyOrquesterTool]>) -> Rc<IndexSet<String>> {
    todo!()
}
