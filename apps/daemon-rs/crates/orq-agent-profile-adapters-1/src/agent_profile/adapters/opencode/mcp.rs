//! Port of apps/daemon/src/agent-profile/adapters/opencode/mcp.ts
//!
//! OpenCode MCP entries (`mcp.<name>` in the config):
//!
//! ```text
//! local:  {type: "local",  command: [cmd, ...args], environment?, cwd?, enabled?, timeout?}
//! remote: {type: "remote", url, headers?, oauth?, enabled?, timeout?}
//! ```
//!
//! Both are `additionalProperties: false` in OpenCode's schema (one unknown key and the whole config fails to load), so only these keys are
//! ever written. An entry `{"enabled": false}` alone is an override for a server defined elsewhere.
//!
//! `environment` and `headers` values are secrets: they never leave this module in a view, only their keys.
use super::jsonc::JsonObject;
use indexmap::IndexMap;
use orq_agent_profile_infra_1::agent_profile::adapters::types::PortableMcpServer;
use orq_api_5::api_pkg::{McpServerDraft, McpServerView};

rt::string_enum! {
    /// `entry.type` of a definition.
    pub enum McpEntryType { Local = "local", Remote = "remote" }
}

/// The entry's type when it is a definition; `None` for an override-only entry. An entry that is not an object has none either:
/// `value.as_object().and_then(mcp_entry_type)`.
pub fn mcp_entry_type(entry: &JsonObject) -> Option<McpEntryType> {
    todo!()
}

/// The editor's view of an entry: secret values replaced by `{set: true}`.
pub fn mcp_view(name: &str, entry: &JsonObject) -> McpServerView {
    todo!()
}

/// The portable form (real secret values) of a definition.
pub fn mcp_portable(name: &str, entry: &JsonObject) -> PortableMcpServer {
    todo!()
}

/// The label of the row's transport chip.
pub fn mcp_meta(entry: &JsonObject) -> IndexMap<String, String> {
    todo!()
}

/// The entry a draft describes, built from OpenCode's known keys only. `existing` (the entry on disk, for an update) supplies kept secrets and
/// the keys the editor does not show (`enabled`, a remote's `oauth`). Fails with `INVALID_ITEM`.
pub fn mcp_entry_from_draft(draft: &McpServerDraft, existing: Option<&JsonObject>) -> rt::Result<JsonObject> {
    todo!()
}

/// The entry for a portable server (a copy from another agent): real values, known keys only.
pub fn mcp_entry_from_portable(server: &PortableMcpServer) -> rt::Result<JsonObject> {
    todo!()
}
