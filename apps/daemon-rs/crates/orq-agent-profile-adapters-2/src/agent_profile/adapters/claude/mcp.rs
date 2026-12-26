//! Port of apps/daemon/src/agent-profile/adapters/claude/mcp.ts
//!
//! Claude MCP server definitions (`~/.claude.json` `mcpServers.<name>`) to and from the wire's views and drafts.
//!
//! Shape (Claude 2.1.280): `{type?: "stdio" | "http" | "sse" | "streamable-http" | …, command, args, env, url, headers, timeout?, …}`; a
//! missing `type` with a `command` is stdio, `streamable-http` is an alias of `http`. Keys this module does not know (`oauth`,
//! `headersHelper`, …) survive an edit.
//!
//! Secret values (`env`, `headers`) leave here only as keys (`SecretEntryView`) or, for a copy between agents, in a
//! [`PortableMcpServer`] that never reaches a client.
use orq_agent_profile_infra_1::agent_profile::adapters::types::PortableMcpServer;
use orq_api_5::api_pkg::{McpServerDraft, McpServerView, McpTransport};
use rt::json::{Map, Value};

/// The fields this module writes; everything else on an existing definition is kept.
const OWNED_FIELDS: [&str; 8] = ["type", "command", "args", "env", "cwd", "url", "headers", "timeout"];

/// The wire transport of a definition; `None` for a type the editor cannot represent (`ws`, `sdk`, …).
pub fn mcp_transport_of(def: &Map<String, Value>) -> Option<McpTransport> {
    todo!()
}

/// The editable view: values of `env` and `headers` replaced by `{set: true}`.
pub fn mcp_view(name: &str, def: &Map<String, Value>) -> McpServerView {
    todo!()
}

/// A one-liner for the row: the command line or the URL.
pub fn mcp_target(def: &Map<String, Value>) -> Option<String> {
    todo!()
}

/// The draft's definition, secrets resolved against `existing` (or nothing, for a create). `existing` (an edit) keeps its unknown keys
/// and, when the transport did not change, its own `type` spelling. Fails with an `AgentProfileError` that never names a value.
pub fn definition_from_draft(draft: &McpServerDraft, existing: Option<&Map<String, Value>>) -> rt::Result<Map<String, Value>> {
    todo!()
}

/// A definition lifted out for another agent, real secret values included.
pub fn portable_from_definition(name: &str, def: &Map<String, Value>) -> PortableMcpServer {
    todo!()
}

/// A portable server as a Claude definition.
pub fn definition_from_portable(server: &PortableMcpServer) -> rt::Result<Map<String, Value>> {
    todo!()
}
