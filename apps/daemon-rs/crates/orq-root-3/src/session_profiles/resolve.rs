//! Port of apps/daemon/src/session-profiles/resolve.ts
//!
//! Agent Profiles, what one agent gets from a profile (spec §4.1, §4.2): the input every per-agent preparer consumes
//! ([`ResolvedAgentProfile`]).
//!
//! Pure: `store.read_source(profile_id)` does the reading (and holds the secret values); [`resolve_for_agent`] only filters and
//! shapes. An item is in the result when it is enabled, readable, its scope includes the agent, and the agent can express it. An
//! enabled, in-scope item that cannot be used is listed in `skipped` with the reason: never silently dropped, and it never blocks
//! the other items or agents.
//!
//! Commands are NOT converted here: Codex ships them as skills, and that is the Codex preparer's job (spec §4.1).
//!
//! The result carries REAL secret values (MCP env/headers): never log it (its `Debug` text included), never return it from a route,
//! never put it in argv.
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{McpTransport, SessionProfileAgentId, SessionProfileAgentScope, SessionProfileSettings};
use orq_config_3::config_pkg::{
    SessionProfileItemEntry, SessionProfileItemRecord, SessionProfileItemSecrets, SessionProfileScopeRecord, SessionProfileSettingsRecord,
};
use rt::json::{Map, Value};
use serde::{Deserialize, Serialize};

/// A profile as `store.read_source` reads it for resolving, WITH secret values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionProfileSource {
    pub profile_id: String,
    pub revision: String,
    pub name: String,
    /// The profile's source directory (see `layout.rs`).
    pub dir: String,
    pub settings: SessionProfileSettingsRecord,
    /// Set when Orquester owns the profile (`manifest.managed`): only then do daemon-internal settings apply.
    pub managed: Option<String>,
    /// `""` when the profile has none.
    pub instructions: String,
    pub items: Vec<SessionProfileItemEntry>,
    /// By item id.
    pub secrets: IndexMap<String, SessionProfileItemSecrets>,
    /// Items whose content is not on disk: a skill without `SKILL.md`, a command file, an empty plugin cache.
    pub missing_content: IndexSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSkill {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The skill's source directory: copy its contents to `<target>/<name>/`.
    pub dir: String,
    pub skill_file: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedCommand {
    pub id: String,
    /// `review`, or `git/pr` (one folder level).
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The command's markdown (frontmatter + body).
    pub file: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedMcpServer {
    pub id: String,
    pub name: String,
    pub transport: McpTransport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// REAL values.
    pub env: IndexMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// REAL values.
    pub headers: IndexMap<String, String>,
    /// Per-agent, non-secret extras as the editor stored them (`MCP_ADVANCED_FIELDS`); map what the agent knows.
    pub advanced: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedHook {
    pub id: String,
    pub name: String,
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_sec: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPlugin {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The plugin's files in the profile's own cache.
    pub cache_dir: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSkippedItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub reason: String,
}

/// [`ResolvedAgentProfile::settings`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAgentSettings {
    pub hide_builtin_skills: bool,
    pub claude_workflow_tool: bool,
    /// Absent = on; `false` only on a managed profile (no wire setting).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_builtin_tools: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAgentProfile {
    pub profile_id: String,
    pub revision: String,
    pub name: String,
    pub agent: SessionProfileAgentId,
    pub settings: ResolvedAgentSettings,
    /// `""` when the profile has none.
    pub instructions: String,
    pub skills: Vec<ResolvedSkill>,
    pub commands: Vec<ResolvedCommand>,
    pub mcp_servers: Vec<ResolvedMcpServer>,
    pub hooks: Vec<ResolvedHook>,
    pub plugins: Vec<ResolvedPlugin>,
    /// Enabled, in-scope items left out for this agent, and why.
    pub skipped: Vec<ResolvedSkippedItem>,
}

/// The profile's settings with every default filled in (spec §4.3). The record keeps values raw (a newer build's shape survives a
/// rewrite); one that does not read is the default here.
pub fn resolve_session_profile_settings(record: Option<&SessionProfileSettingsRecord>) -> SessionProfileSettings {
    todo!("{}", record.is_some())
}

/// Knowledge Graph: the collection ids a profile ticks, as stored; `None` when it never set them (none ticked). A value this build
/// cannot read counts as none ticked (fail closed: the chat sees no collection); non-id entries in a list are skipped. Ids of
/// deleted collections are kept (the caller ignores what no longer exists).
pub fn knowledge_collections_of(record: Option<&SessionProfileSettingsRecord>) -> Option<Vec<String>> {
    todo!("{}", record.is_some())
}

/// Knowledge Graph: the graph ids a profile selects whole, as stored; `None` when it never set them. Read like
/// [`knowledge_collections_of`]: a value this build cannot read counts as none (fail closed), non-id entries are skipped, ids of
/// deleted graphs are kept.
pub fn knowledge_graphs_of(record: Option<&SessionProfileSettingsRecord>) -> Option<Vec<String>> {
    todo!("{}", record.is_some())
}

/// A stored scope as the wire shows it: unknown agent ids (a newer build's) are left out. `None` when nothing known is left: the
/// item applies to no agent this build has.
pub fn wire_scope(scope: &SessionProfileScopeRecord) -> Option<SessionProfileAgentScope> {
    todo!("{scope:?}")
}

/// Why `agent` cannot load `record` even though it is in scope, or `None` when it can: an invalid scope for the kind (a hook or
/// plugin for "all"), an MCP transport the agent lacks, a hook event the agent does not fire.
pub fn item_unsupported_reason(record: &SessionProfileItemRecord, agent: SessionProfileAgentId) -> Option<String> {
    todo!("{} {agent}", record.id)
}

/// [`ResolvedAgentProfile`] of `source` for `agent` (see the module header).
pub fn resolve_for_agent(source: &SessionProfileSource, agent: SessionProfileAgentId) -> ResolvedAgentProfile {
    todo!("{} {agent}", source.profile_id)
}
