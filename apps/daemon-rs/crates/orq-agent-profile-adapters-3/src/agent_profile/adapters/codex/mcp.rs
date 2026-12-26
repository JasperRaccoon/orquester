//! Port of apps/daemon/src/agent-profile/adapters/codex/mcp.ts
//!
//! Codex MCP servers: `[mcp_servers.<name>]` in `config.toml` (spec §3, §4.6).
//!
//! - stdio: `command`, `args`, `env` (a table: secret values), `env_vars` (names forwarded from the parent env), `cwd`;
//! - streamable HTTP: `url`, `bearer_token_env_var`, `http_headers` (a table: secret values), `env_http_headers` (header → env var
//!   name);
//! - both: `enabled`, `required`, `startup_timeout_sec`, `tool_timeout_sec`, `enabled_tools`, `disabled_tools`, and more this module
//!   does not own.
//!
//! A transport's field on the other transport is a load error in Codex ("url is not supported for stdio"), so switching transport drops
//! the old transport's fields. Every field this module does not own (`enabled`, `env_vars`, `env_http_headers`, anything newer)
//! survives an edit. Secret values never leave this module except through [`portable_from_entry`].
use orq_agent_profile_infra_1::agent_profile::adapters::types::PortableMcpServer;
use orq_api_5::api_pkg::{McpServerDraft, McpServerView, McpTransport};
use rt::Result;
use rt::json::{Map, Value};

/// A `[mcp_servers.<name>]` table.
pub type CodexMcpEntry = Map<String, Value>;

const STDIO_FIELDS: &[&str] = &["command", "args", "env", "env_vars", "cwd"];
const HTTP_FIELDS: &[&str] = &["url", "bearer_token_env_var", "http_headers", "env_http_headers"];
/// Advanced fields that belong to the HTTP transport only.
const HTTP_ONLY_ADVANCED: &[&str] = &["bearer_token_env_var"];

/// `Http` when the entry has a `url`, else `Stdio`.
pub fn mcp_transport(entry: &CodexMcpEntry) -> McpTransport {
    if entry.get("url").is_some_and(Value::is_string) { McpTransport::Http } else { McpTransport::Stdio }
}

/// Codex's own flag: absent means on.
pub fn mcp_enabled(entry: &CodexMcpEntry) -> bool {
    entry.get("enabled") != Some(&Value::Bool(false))
}

/// The editor's view: env and header VALUES replaced by `{key, set: true}`.
pub fn mcp_view(name: &str, entry: &CodexMcpEntry) -> McpServerView {
    todo!()
}

/// Every secret value an entry holds (for redacting error text).
pub fn mcp_secret_values(entry: Option<&CodexMcpEntry>) -> Vec<String> {
    todo!()
}

/// The `[mcp_servers.<name>]` table a draft makes, built on `existing` (an edit keeps every field it does not own). Validates
/// everything first; an env/header `keep` takes the value from `existing`. Codex has no SSE transport.
pub fn mcp_entry_from_draft(draft: &McpServerDraft, existing: Option<&CodexMcpEntry>) -> Result<CodexMcpEntry> {
    todo!()
}

/// The server with its real secret values, for a copy to another agent.
pub fn portable_from_entry(name: &str, entry: &CodexMcpEntry) -> PortableMcpServer {
    todo!()
}

/// A portable server (already converted for Codex) as a draft with real values.
pub fn draft_from_portable(server: &PortableMcpServer) -> McpServerDraft {
    todo!()
}
