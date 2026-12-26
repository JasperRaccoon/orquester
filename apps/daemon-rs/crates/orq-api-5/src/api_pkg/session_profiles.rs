//! Port of packages/api/src/session-profiles.ts
//!
//! Agent Profiles: Orquester-owned, per-session kits of instructions, skills, MCP servers, plugins, hooks and commands
//! (docs/superpowers/specs/2026-10-18-agent-profiles-design.md).
//!
//! Code name `SessionProfile…` so nothing here can be confused with the per-agent GLOBAL config editor in `agent_profile` (user-facing
//! "Agent config"). A chat with no `profileId` is "Global": the agent's own setup, exactly as before.
//!
//! Concurrency: every profile has ONE opaque `revision`. Every mutation of a profile (its fields, settings, instructions, or any of its
//! items) carries the revision the client holds; a stale one is refused with 409 `PROFILE_CONFLICT` (`{error: {code, message}}`, the
//! agent-profile shape) and the client refetches. Every successful mutation answers the fresh [`SessionProfileDetail`].
//!
//! Secrets: an MCP server's `env` and `headers` VALUES never cross the wire. A view carries `{key, set: true}`; a draft sends
//! `{key, value}` (set or replace), `{key, keep: true}` (unchanged) or leaves the key out (removed): the agent-profile convention
//! (`SecretEntryView`, `SecretEntryDraft`).

use super::agent_profile::{
    AGENT_PROFILE_AGENTS, AgentProfileAgentId, HookDraft, HookView, MarkdownDocumentDraft, MarkdownDocumentView, McpServerDraft, McpServerView,
};
use indexmap::IndexMap;
use orq_api_4::api_pkg::knowledge::{KNOWLEDGE_COLLECTIONS_MAX, KNOWLEDGE_GRAPHS_MAX};
use rt::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::LazyLock;

// Agents, kinds, scope

/// The four agents a profile can target (the same ids as the agent-config editor's).
pub const SESSION_PROFILE_AGENTS: &[SessionProfileAgentId] = AGENT_PROFILE_AGENTS;

/// An agent a profile can target.
pub type SessionProfileAgentId = AgentProfileAgentId;

/// Whether an unknown value is a [`SessionProfileAgentId`].
pub fn is_session_profile_agent_id(value: &Value) -> bool {
    super::agent_profile::is_agent_profile_agent_id(value)
}

/// Every item kind but the instructions, which are one document per profile (spec §4.1).
pub const SESSION_PROFILE_ITEM_KINDS: &[SessionProfileItemKind] = SessionProfileItemKind::ALL;

rt::string_enum! {
    /// One of [`SESSION_PROFILE_ITEM_KINDS`].
    pub enum SessionProfileItemKind { Mcp = "mcp", Skill = "skill", Plugin = "plugin", Hook = "hook", Command = "command" }
}
default_is!(SessionProfileItemKind::Mcp);
impl From<super::agent_profile::ProfileDocumentKind> for SessionProfileItemKind {
    fn from(kind: super::agent_profile::ProfileDocumentKind) -> Self {
        match kind {
            super::agent_profile::ProfileDocumentKind::Skill => SessionProfileItemKind::Skill,
            super::agent_profile::ProfileDocumentKind::Command => SessionProfileItemKind::Command,
        }
    }
}
impl From<SessionProfileItemKind> for super::agent_profile::ProfileItemKind {
    fn from(kind: SessionProfileItemKind) -> Self {
        match kind {
            SessionProfileItemKind::Mcp => Self::Mcp,
            SessionProfileItemKind::Skill => Self::Skill,
            SessionProfileItemKind::Plugin => Self::Plugin,
            SessionProfileItemKind::Hook => Self::Hook,
            SessionProfileItemKind::Command => Self::Command,
        }
    }
}

/// Whether an unknown value is a [`SessionProfileItemKind`].
pub fn is_session_profile_item_kind(value: &Value) -> bool {
    value.as_str().is_some_and(|text| SessionProfileItemKind::from_name(text).is_some())
}

/// The kinds that always apply to exactly ONE agent (spec §4.2): a plugin is one agent's plugin, a hook is written in one
/// agent's own event vocabulary. Their scope must be a one-element list.
pub const SESSION_PROFILE_SINGLE_AGENT_KINDS: &[SessionProfileItemKind] = &[SessionProfileItemKind::Plugin, SessionProfileItemKind::Hook];

/// The agents a hook item may target: those with a hook kind of their own. OpenCode has none — its hooks are JS plugins (spec
/// §4.2).
pub const SESSION_PROFILE_HOOK_AGENTS: &[SessionProfileAgentId] =
    &[SessionProfileAgentId::Claude, SessionProfileAgentId::Codex, SessionProfileAgentId::Grok];

/// Which agents an item applies to (spec §4.2): every agent, or a NON-EMPTY list. Plugins and hooks are always a one-element
/// list.
/// `"all"` or an array on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum SessionProfileAgentScope {
    #[default]
    All,
    Agents(Vec<SessionProfileAgentId>),
}
impl SessionProfileAgentScope {
    /// Whether the scope names `agent`: `scope === "all" || scope.includes(agent)`.
    pub fn includes(&self, agent: SessionProfileAgentId) -> bool {
        match self {
            SessionProfileAgentScope::All => true,
            SessionProfileAgentScope::Agents(agents) => agents.contains(&agent),
        }
    }
    /// The list, unless the scope is `"all"`.
    pub fn agents(&self) -> Option<&[SessionProfileAgentId]> {
        match self {
            SessionProfileAgentScope::All => None,
            SessionProfileAgentScope::Agents(agents) => Some(agents),
        }
    }
}
impl Serialize for SessionProfileAgentScope {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            SessionProfileAgentScope::All => serializer.serialize_str("all"),
            SessionProfileAgentScope::Agents(agents) => agents.serialize(serializer),
        }
    }
}
impl<'de> Deserialize<'de> for SessionProfileAgentScope {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        if value.as_str() == Some("all") {
            return Ok(SessionProfileAgentScope::All);
        }
        serde_json::from_value(value).map(SessionProfileAgentScope::Agents).map_err(serde::de::Error::custom)
    }
}

/// Why a scope is not valid for `kind`, or `null` when it is: a list must be non-empty, name only known agents, no agent
/// twice; a plugin or hook names exactly one agent (a hook one of [`SESSION_PROFILE_HOOK_AGENTS`]).
pub fn session_profile_scope_problem(kind: SessionProfileItemKind, scope: &Value) -> Option<String> {
    let single = SESSION_PROFILE_SINGLE_AGENT_KINDS.contains(&kind);
    let one_agent = || Some(format!("A {kind} applies to exactly one agent."));
    if scope.as_str() == Some("all") {
        return if single { one_agent() } else { None };
    }
    let Some(scope) = scope.as_array().filter(|scope| !scope.is_empty()) else {
        return Some("The agent scope must be \"all\" or a non-empty list of agents.".into());
    };
    let agents: Option<Vec<SessionProfileAgentId>> =
        scope.iter().map(|agent| agent.as_str().and_then(SessionProfileAgentId::from_name)).collect();
    let Some(agents) = agents else {
        let known: Vec<&str> = SESSION_PROFILE_AGENTS.iter().map(|agent| agent.as_str()).collect();
        return Some(format!("The agent scope names an unknown agent; use {}.", known.join(", ")));
    };
    if agents.iter().collect::<HashSet<_>>().len() != agents.len() {
        return Some("The agent scope names an agent twice.".into());
    }
    if single && agents.len() != 1 {
        return one_agent();
    }
    if kind == SessionProfileItemKind::Hook && !SESSION_PROFILE_HOOK_AGENTS.contains(&agents[0]) {
        return Some(format!("{} has no hooks of its own; add an OpenCode plugin instead.", agents[0]));
    }
    None
}

// Settings (spec §4.3)

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileSettings {
    /// Per agent: hide the CLI's own built-in skills in this profile's chats. Default `true` for every agent.
    pub hide_builtin_skills: IndexMap<SessionProfileAgentId, bool>,
    /// Claude: keep the Workflow tool (and its `workflow-authoring` skill). Default `true`.
    pub claude_workflow_tool: bool,
    /// Knowledge Graph plugin (`knowledge.ts`): the collection ids this profile's chats see. Absent (an older daemon, or
    /// never set) = none ticked: the chat sees no collection, though it can still save. Ids of collections deleted since are
    /// kept and ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub knowledge_collections: Option<Vec<String>>,
    /// Knowledge Graph plugin: the graph ids this profile's chats see WHOLE: every collection, the ones created later
    /// included, and Unfiled entries. Absent = none. Ids of graphs deleted since are kept and ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub knowledge_graphs: Option<Vec<String>>,
}

/// A settings change: only the fields (and agents) named are changed.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileSettingsDraft {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hide_builtin_skills: Option<IndexMap<SessionProfileAgentId, bool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_workflow_tool: Option<bool>,
    /// Replaces the whole list (`[]` = none ticked). At most [`SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub knowledge_collections: Option<Vec<String>>,
    /// Replaces the whole list (`[]` = no whole graph). At most [`SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub knowledge_graphs: Option<Vec<String>>,
}

/// The most collection ids one profile ticks: the plugin's cap on collections in one graph, for every graph there can be.
pub const SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX: usize = KNOWLEDGE_COLLECTIONS_MAX * KNOWLEDGE_GRAPHS_MAX;

/// The most graph ids one profile selects whole: the plugin's own cap on graphs.
pub const SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX: usize = KNOWLEDGE_GRAPHS_MAX;

/// A collection id as a profile stores it: one safe token (`kc_…`), never a path or a name.
pub static SESSION_PROFILE_KNOWLEDGE_COLLECTION_ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| rt::re!(r"^[A-Za-z0-9_-]{1,64}$").clone());

/// Also [`SessionProfileSettings::default`], and what a missing field reads as.
pub static SESSION_PROFILE_DEFAULT_SETTINGS: LazyLock<SessionProfileSettings> = LazyLock::new(SessionProfileSettings::default);
impl Default for SessionProfileSettings {
    fn default() -> Self {
        SessionProfileSettings {
            hide_builtin_skills: SESSION_PROFILE_AGENTS.iter().map(|agent| (*agent, true)).collect(),
            claude_workflow_tool: true,
            knowledge_collections: None,
            knowledge_graphs: None,
        }
    }
}

/// [`SessionProfileItem::unsupported`].
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileItemUnsupported {
    pub agent: SessionProfileAgentId,
    pub reason: String,
}

rt::string_enum! {
    /// [`SessionProfilePluginSource::type`].
    pub enum SessionProfilePluginSourceType { Marketplace = "marketplace", Global = "global" }
}
default_is!(SessionProfilePluginSourceType::Marketplace);

/// Where a plugin item's files were copied from (provenance; spec §4.5). Recorded when the files land in the profile's plugin
/// cache; never a secret.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfilePluginSource {
    /// `marketplace`: one of the agent's known marketplaces; `global`: the agent's own installed plugin (or OpenCode plugin
    /// file).
    pub r#type: SessionProfilePluginSourceType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace: Option<String>,
    /// The commit of the marketplace checkout or of the repository fetched for it, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// A remote source that was cloned (credential-free URL) and its branch or tag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
    /// ISO time the files were copied.
    pub copied_at: String,
}

/// What a plugin item records. Its files live in the profile's own plugin cache (spec §4.5).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfilePluginView {
    /// The plugin's name as its agent knows it.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Whether the profile's plugin cache holds the plugin's files yet.
    pub cached: bool,
    /// Where the files came from (absent on records made before it was recorded).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<SessionProfilePluginSource>,
}

/// A plugin's record. Its files arrive only through `…/plugins`, Import from Global, copy from profile and profile import.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfilePluginDraft {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A hook item: one agent's own hook format (spec §4.2). `name` defaults to the event.
pub type SessionProfileHookView = HookView;

/// One row of a profile's item list.
/// TS's union by `kind` is one struct here: [`SessionProfileItem::mcp`], `hook` and `plugin` are set exactly for the kind they name.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileItem {
    /// Stable, minted by the daemon at create; never changes (a rename keeps it).
    pub id: String,
    pub kind: SessionProfileItemKind,
    /// Skill / command / MCP server name as the agent will see it; a plugin's name; a hook's label.
    pub name: String,
    pub enabled: bool,
    pub agents: SessionProfileAgentScope,
    /// A skill's or command's frontmatter `description`; a plugin's description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Agents in scope that cannot load this item, and why (e.g. an MCP transport the agent lacks, spec §4.2). The item is skipped for
    /// them; it never blocks the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<Vec<SessionProfileItemUnsupported>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// `kind: "mcp"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpServerView>,
    /// `kind: "hook"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook: Option<SessionProfileHookView>,
    /// `kind: "plugin"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<SessionProfilePluginView>,
}

/// `GET sessionProfileRoutes.item(id, itemId)`: a row plus its content.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SessionProfileItemDetail {
    Skill {
        item: SessionProfileItem,
        document: MarkdownDocumentView,
        /// A skill's other files, relative to its directory (read-only here).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<Vec<String>>,
    },
    Command {
        item: SessionProfileItem,
        document: MarkdownDocumentView,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<Vec<String>>,
    },
    Mcp {
        item: SessionProfileItem,
        mcp: McpServerView,
    },
    Hook {
        item: SessionProfileItem,
        hook: SessionProfileHookView,
    },
    Plugin {
        item: SessionProfileItem,
        plugin: SessionProfilePluginView,
    },
}
impl SessionProfileItemDetail {
    /// The row, whatever its kind.
    pub fn item(&self) -> &SessionProfileItem {
        match self {
            SessionProfileItemDetail::Skill { item, .. }
            | SessionProfileItemDetail::Command { item, .. }
            | SessionProfileItemDetail::Mcp { item, .. }
            | SessionProfileItemDetail::Hook { item, .. }
            | SessionProfileItemDetail::Plugin { item, .. } => item,
        }
    }
    /// The `kind` tag.
    pub fn kind(&self) -> SessionProfileItemKind {
        match self {
            SessionProfileItemDetail::Skill { .. } => SessionProfileItemKind::Skill,
            SessionProfileItemDetail::Command { .. } => SessionProfileItemKind::Command,
            SessionProfileItemDetail::Mcp { .. } => SessionProfileItemKind::Mcp,
            SessionProfileItemDetail::Hook { .. } => SessionProfileItemKind::Hook,
            SessionProfileItemDetail::Plugin { .. } => SessionProfileItemKind::Plugin,
        }
    }
}

/// An item as the client sends it. A skill's or command's `document.name` is the item's name; on update the frontmatter is
/// MERGED into the stored one (keys the draft leaves out are kept, a `null` removes one) and a skill's `name` frontmatter
/// always equals the item's name. An MCP server's secrets follow [`SecretEntryDraft`]. A hook's `name` is optional (defaults
/// to the event).
///
/// In every variant, `agents` absent: `"all"` on create (plugins and hooks have no default and must name their agent), unchanged on
/// update; `enabled` absent: on at create, unchanged on update.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SessionProfileItemDraft {
    Skill {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agents: Option<SessionProfileAgentScope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        document: MarkdownDocumentDraft,
    },
    Command {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agents: Option<SessionProfileAgentScope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        document: MarkdownDocumentDraft,
    },
    Mcp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agents: Option<SessionProfileAgentScope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        mcp: McpServerDraft,
    },
    Hook {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agents: Option<SessionProfileAgentScope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        hook: HookDraft,
    },
    Plugin {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agents: Option<SessionProfileAgentScope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        plugin: SessionProfilePluginDraft,
    },
}
impl SessionProfileItemDraft {
    /// The `kind` tag.
    pub fn kind(&self) -> SessionProfileItemKind {
        match self {
            SessionProfileItemDraft::Skill { .. } => SessionProfileItemKind::Skill,
            SessionProfileItemDraft::Command { .. } => SessionProfileItemKind::Command,
            SessionProfileItemDraft::Mcp { .. } => SessionProfileItemKind::Mcp,
            SessionProfileItemDraft::Hook { .. } => SessionProfileItemKind::Hook,
            SessionProfileItemDraft::Plugin { .. } => SessionProfileItemKind::Plugin,
        }
    }
    /// `draft.agents`.
    pub fn agents(&self) -> Option<&SessionProfileAgentScope> {
        match self {
            SessionProfileItemDraft::Skill { agents, .. }
            | SessionProfileItemDraft::Command { agents, .. }
            | SessionProfileItemDraft::Mcp { agents, .. }
            | SessionProfileItemDraft::Hook { agents, .. }
            | SessionProfileItemDraft::Plugin { agents, .. } => agents.as_ref(),
        }
    }
    /// `draft.enabled`.
    pub fn enabled(&self) -> Option<bool> {
        match self {
            SessionProfileItemDraft::Skill { enabled, .. }
            | SessionProfileItemDraft::Command { enabled, .. }
            | SessionProfileItemDraft::Mcp { enabled, .. }
            | SessionProfileItemDraft::Hook { enabled, .. }
            | SessionProfileItemDraft::Plugin { enabled, .. } => *enabled,
        }
    }
}

/// A stored item this build cannot read (a hand edit, a newer build's kind): kept on disk untouched.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileItemError {
    /// The item's id when the record has a readable one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    pub message: String,
}

rt::string_enum! {
    // Preparation status (spec §6.5)

    /// One agent's preparation of a profile's current revision. `not-prepared`: nothing has been built yet (or no preparer exists
    /// for the agent). Codex prepares per account; its state here is the profile-level summary (any failure → `failed`).
    pub enum SessionProfilePrepareState {
        Preparing = "preparing",
        Ready = "ready",
        Failed = "failed",
        NotPrepared = "not-prepared",
    }
}
default_is!(SessionProfilePrepareState::Preparing);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfilePrepareStatus {
    pub agent: SessionProfileAgentId,
    pub state: SessionProfilePrepareState,
    /// Why it failed (or what it is waiting on). Never quotes a secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub updated_at: String,
}

/// `GET sessionProfileRoutes.prepareStatus(id)`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfilePrepareStatusResponse {
    pub profile_id: String,
    pub revision: String,
    pub agents: Vec<SessionProfilePrepareStatus>,
}

// Profiles

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileItemCount {
    #[serde(with = "rt::serde_ext::int")]
    pub total: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub enabled: i64,
}

/// A library card (spec §5.1).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileSummary {
    /// Stable, minted at create (a UUID); the name is editable.
    pub id: String,
    pub name: String,
    /// An emoji or an icon key the UI understands; absent = the UI's default icon.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub description: String,
    pub revision: String,
    pub created_at: String,
    pub updated_at: String,
    pub counts: IndexMap<SessionProfileItemKind, SessionProfileItemCount>,
    pub has_instructions: bool,
    /// One entry per agent, in [`SESSION_PROFILE_AGENTS`] order.
    pub preparation: Vec<SessionProfilePrepareStatus>,
}

/// The profile editor (spec §5.2).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileDetail {
    #[serde(flatten)]
    pub summary: SessionProfileSummary,
    pub settings: SessionProfileSettings,
    pub items: Vec<SessionProfileItem>,
    /// Stored items that could not be read; they stay on disk and are never loaded.
    pub item_errors: Vec<SessionProfileItemError>,
}
extends!(SessionProfileDetail.summary: SessionProfileSummary);

/// A profile directory that could not be read at all; it is never loaded and never rewritten.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileListError {
    pub profile_id: String,
    pub message: String,
}

// Requests and responses

/// Longest profile name, description and icon the daemon accepts.
pub const SESSION_PROFILE_NAME_MAX: usize = 80;

pub const SESSION_PROFILE_DESCRIPTION_MAX: usize = 2000;

pub const SESSION_PROFILE_ICON_MAX: usize = 64;

/// `GET sessionProfileRoutes.list`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileListResponse {
    pub profiles: Vec<SessionProfileSummary>,
    pub errors: Vec<SessionProfileListError>,
}

/// `POST sessionProfileRoutes.list` → 201 [`SessionProfileDetail`]. Names are unique (case-insensitive).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateSessionProfileRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<SessionProfileSettingsDraft>,
}

/// `PUT sessionProfileRoutes.profile(id)` → [`SessionProfileDetail`]. Absent fields are unchanged; `icon: null` clears it.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateSessionProfileRequest {
    pub revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub icon: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<SessionProfileSettingsDraft>,
}

/// `DELETE sessionProfileRoutes.profile(id)?revision=[&expectWorkflowUses=a,b]` → [`DeleteSessionProfileResponse`].
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeleteSessionProfileQuery {
    pub revision: String,
    /// The delete guard (spec 2026-10-18 §5.5, the saved-prompt `expectWorkflowUses` pattern): a precondition,
    /// comma-separated workflow ids (empty: none). Refused with 409 [`SESSION_PROFILE_WORKFLOW_USES_CHANGED`], nothing
    /// deleted, unless the workflows whose agent blocks launch with this profile (the workflow reference index, read in the
    /// delete's own step — `workflowRoutes.profileReferences`) are exactly these, in any order: and known. The right rail
    /// lists those workflows in its confirmation and sends the ids it showed; absent: unchecked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_workflow_uses: Option<String>,
}

/// 409 code: the workflows using a profile are not (or no longer) the ones `expectWorkflowUses` named.
pub const SESSION_PROFILE_WORKFLOW_USES_CHANGED: &str = "WORKFLOW_USES_CHANGED";

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeleteSessionProfileResponse {
    pub profile_id: String,
    pub deleted: bool,
}

/// `POST sessionProfileRoutes.duplicate(id)` → 201 [`SessionProfileDetail`]: a full copy (items, secrets, plugin cache) under
/// a new id. `name` absent: "<name> copy" (made unique).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DuplicateSessionProfileRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// `POST sessionProfileRoutes.items(id)` → 201 [`SessionProfileMutationResponse`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionProfileItemRequest {
    pub revision: String,
    pub draft: SessionProfileItemDraft,
}

/// `PUT sessionProfileRoutes.item(id, itemId)`; the draft's kind must be the item's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionProfileItemRequest {
    pub revision: String,
    pub draft: SessionProfileItemDraft,
}

/// `POST sessionProfileRoutes.itemEnabled(id, itemId)`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetSessionProfileItemEnabledRequest {
    pub revision: String,
    pub enabled: bool,
}

/// `DELETE sessionProfileRoutes.item(id, itemId)?revision=`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeleteSessionProfileItemQuery {
    pub revision: String,
}

/// Every item mutation's answer: the fresh profile, and the item it created or changed.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileMutationResponse {
    pub profile: SessionProfileDetail,
    /// Absent for a delete.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
}

/// `GET sessionProfileRoutes.instructions(id)`: `text` is `""` when the profile has none.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileInstructionsResponse {
    pub text: String,
    /// The PROFILE's revision (instructions have no revision of their own).
    pub revision: String,
}

/// `PUT sessionProfileRoutes.instructions(id)` → [`SessionProfileDetail`]. `""` removes them.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WriteSessionProfileInstructionsRequest {
    pub revision: String,
    pub text: String,
}

rt::string_enum! {
    // Filling a profile (spec §4.5): Import from Global, Git / .zip / .md, copy from another profile, marketplace plugins, export
    // and import of a whole profile

    /// What an import does with an item whose kind and name the profile already has (for an overlapping agent scope): refuse the
    /// whole import (409 `ITEM_EXISTS`), replace the profile's item, keep both (the new one gets a `-2` style suffix; a plugin or
    /// an identical hook cannot be kept twice and is skipped instead), or skip the new one. Every outcome other than a plain add
    /// is listed in the response's `notes`.
    pub enum SessionProfileImportConflictPolicy {
        Fail = "fail",
        Replace = "replace",
        KeepBoth = "keep-both",
        Skip = "skip",
    }
}
default_is!(SessionProfileImportConflictPolicy::Fail);

rt::string_enum! {
    /// What instructions brought into a profile do to the profile's own.
    pub enum SessionProfileInstructionsMode { Replace = "replace", Append = "append" }
}
default_is!(SessionProfileInstructionsMode::Replace);

/// Every import, copy and plugin add answers the fresh profile, the ids of the items it created, and what the owner should
/// know (renamed, replaced, skipped, frontmatter keys dropped, an MCP server whose secret values must be entered again).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileImportResponse {
    pub profile: SessionProfileDetail,
    pub item_ids: Vec<String>,
    pub notes: Vec<String>,
}

/// One item of an agent's Global setup, as Import from Global offers it.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileGlobalItem {
    /// The Agent config item id (`skill:review`, `hook:Stop:…`): what the import request names.
    pub id: String,
    pub kind: SessionProfileItemKind,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The profile already has an item of this kind and name (the import's conflict policy applies).
    pub exists: bool,
    /// Why it cannot be imported (it comes from a plugin, another agent owns it, an npm plugin…); absent when it can.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileGlobalInstructions {
    pub exists: bool,
    #[serde(with = "rt::serde_ext::int")]
    pub bytes: i64,
}

/// `GET sessionProfileRoutes.importGlobal(id)?agent=`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileGlobalSourceResponse {
    pub agent: SessionProfileAgentId,
    pub installed: bool,
    pub instructions: SessionProfileGlobalInstructions,
    pub items: Vec<SessionProfileGlobalItem>,
}

/// `POST sessionProfileRoutes.importGlobal(id)` → [`SessionProfileImportResponse`]. Items are COPIED (Global is never
/// changed). Skills, commands and MCP servers get `agents` (default `"all"`); when that names one agent other than the
/// source, frontmatter and MCP settings are converted for it (the Agent config copy rules). Hooks and plugins keep their
/// agent. MCP secret values are copied into the profile's secrets file (never returned). `instructions` copies the agent's
/// global instruction file too.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSessionProfileFromGlobalRequest {
    pub revision: String,
    pub agent: SessionProfileAgentId,
    pub item_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<SessionProfileAgentScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<SessionProfileInstructionsMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<SessionProfileImportConflictPolicy>,
}

/// `POST sessionProfileRoutes.importGit(id) {url}` and `POST sessionProfileRoutes.importUpload(id)?name=` (a `.zip` or `.md`
/// as an `application/octet-stream` body) scan into candidates: the Agent config scan's shape (`ProfileImportScanResponse`),
/// whose `kind` and `name` are what the profile will get (commands stay commands) and whose `exists` is checked against the
/// profile.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileImportGitRequest {
    pub url: String,
}

/// `POST sessionProfileRoutes.importScan(id, importId)` → [`SessionProfileImportResponse`]: takes the picks of a scan.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TakeSessionProfileImportRequest {
    pub revision: String,
    pub picks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<SessionProfileAgentScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<SessionProfileImportConflictPolicy>,
}

/// `POST sessionProfileRoutes.copyFrom(id)` → [`SessionProfileImportResponse`]: copies items of another profile: their files,
/// plugin caches and secret values: keeping their scope.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CopySessionProfileItemsRequest {
    pub revision: String,
    pub from_profile_id: String,
    pub item_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<SessionProfileInstructionsMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<SessionProfileImportConflictPolicy>,
}

/// Where a plugin added to a profile comes from: a plugin of one of the agent's known marketplaces (browsed with the Agent
/// config routes `marketplacePlugins` / `pluginPreview`), or one of the agent's installed Global plugins: for OpenCode, a
/// plugin file: by Agent config id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SessionProfilePluginSourceRequest {
    Marketplace { marketplace: String, plugin: String },
    Global { item_id: String },
}

rt::string_enum! {
    /// [`SessionProfileImportConflictPolicy`] without `keep-both`.
    pub enum SessionProfilePluginConflictPolicy { Fail = "fail", Replace = "replace", Skip = "skip" }
}
impl From<SessionProfilePluginConflictPolicy> for SessionProfileImportConflictPolicy {
    fn from(policy: SessionProfilePluginConflictPolicy) -> Self {
        match policy {
            SessionProfilePluginConflictPolicy::Fail => SessionProfileImportConflictPolicy::Fail,
            SessionProfilePluginConflictPolicy::Replace => SessionProfileImportConflictPolicy::Replace,
            SessionProfilePluginConflictPolicy::Skip => SessionProfileImportConflictPolicy::Skip,
        }
    }
}

/// `POST sessionProfileRoutes.plugins(id)` → [`SessionProfileImportResponse`]: copies the plugin's files into the profile's
/// own plugin cache (never into an agent's plugin dirs). A remote marketplace source is cloned first. The item applies to
/// `agent` only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddSessionProfilePluginRequest {
    pub revision: String,
    pub agent: SessionProfileAgentId,
    pub source: SessionProfilePluginSourceRequest,
    /// `keep-both` is refused for a plugin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<SessionProfilePluginConflictPolicy>,
}

/// `GET sessionProfileRoutes.exportProfile(id)` → `application/zip`: a portable copy of the profile: `orquester-export.json`
/// (format marker), `profile.json` (the manifest: items, scopes, settings; MCP env/header KEYS only: secret VALUES are never
/// exported), `instructions.md`, `skills/<itemId>/…`, `commands/<itemId>.md`, `plugins/<itemId>/…`. Items the daemon cannot
/// read are left out.
pub const SESSION_PROFILE_EXPORT_FORMAT: &str = "orquester-agent-profile";

pub const SESSION_PROFILE_EXPORT_VERSION: i64 = 1;

/// `POST sessionProfileRoutes.importProfile?name=` (an export `.zip` as an `application/octet-stream` body) → 201: a NEW
/// profile built from it (its name made unique). Validated strictly: anything unexpected refuses the whole file. MCP servers
/// that need secret values are listed in `notes`: enter them again (until then they are skipped at launch).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ImportSessionProfileResponse {
    pub profile: SessionProfileDetail,
    pub notes: Vec<String>,
}

/// Every Agent Profiles route. Both transports (the unix socket and the bearer-gated HTTP app).
///
/// Reserved for later tasks (do not reuse this path for anything else): `…/:id/prepare` (re-run preparation).
pub mod session_profile_routes {
    use rt::uri::encode_uri_component as enc;

    /// `GET` → `SessionProfileListResponse`; `POST` `CreateSessionProfileRequest` → 201 detail.
    pub const LIST: &str = "/api/session-profiles";
    /// `GET` → detail; `PUT` `UpdateSessionProfileRequest`; `DELETE ?revision=`.
    pub fn profile(profile_id: &str) -> String {
        format!("{LIST}/{}", enc(profile_id))
    }
    /// `POST` `DuplicateSessionProfileRequest` → 201 detail.
    pub fn duplicate(profile_id: &str) -> String {
        format!("{}/duplicate", profile(profile_id))
    }
    /// `POST` `CreateSessionProfileItemRequest` → 201 `SessionProfileMutationResponse`.
    pub fn items(profile_id: &str) -> String {
        format!("{}/items", profile(profile_id))
    }
    /// `GET` → `SessionProfileItemDetail`; `PUT` `UpdateSessionProfileItemRequest`; `DELETE ?revision=`.
    pub fn item(profile_id: &str, item_id: &str) -> String {
        format!("{}/items/{}", profile(profile_id), enc(item_id))
    }
    /// `POST` `SetSessionProfileItemEnabledRequest` → `SessionProfileMutationResponse`.
    pub fn item_enabled(profile_id: &str, item_id: &str) -> String {
        format!("{}/enabled", item(profile_id, item_id))
    }
    /// `GET` → `SessionProfileInstructionsResponse`; `PUT` `WriteSessionProfileInstructionsRequest` → detail.
    pub fn instructions(profile_id: &str) -> String {
        format!("{}/instructions", profile(profile_id))
    }
    /// `GET` → `SessionProfilePrepareStatusResponse`.
    pub fn prepare_status(profile_id: &str) -> String {
        format!("{}/prepare-status", profile(profile_id))
    }
    /// `GET ?agent=` → `SessionProfileGlobalSourceResponse`; `POST` `ImportSessionProfileFromGlobalRequest` →
    /// `SessionProfileImportResponse`.
    pub fn import_global(profile_id: &str) -> String {
        format!("{}/imports/global", profile(profile_id))
    }
    /// `POST` `SessionProfileImportGitRequest` → `ProfileImportScanResponse`.
    pub fn import_git(profile_id: &str) -> String {
        format!("{}/imports/git", profile(profile_id))
    }
    /// `POST ?name=` (`application/octet-stream`: a `.zip` or `.md`) → `ProfileImportScanResponse`.
    pub fn import_upload(profile_id: &str) -> String {
        format!("{}/imports/upload", profile(profile_id))
    }
    /// `POST` `TakeSessionProfileImportRequest` → `SessionProfileImportResponse`.
    pub fn import_scan(profile_id: &str, import_id: &str) -> String {
        format!("{}/imports/{}", profile(profile_id), enc(import_id))
    }
    /// `POST` `CopySessionProfileItemsRequest` → `SessionProfileImportResponse`.
    pub fn copy_from(profile_id: &str) -> String {
        format!("{}/copy-from", profile(profile_id))
    }
    /// `POST` `AddSessionProfilePluginRequest` → `SessionProfileImportResponse`.
    pub fn plugins(profile_id: &str) -> String {
        format!("{}/plugins", profile(profile_id))
    }
    /// `GET` → `application/zip` (see `SESSION_PROFILE_EXPORT_FORMAT`).
    pub fn export_profile(profile_id: &str) -> String {
        format!("{}/export", profile(profile_id))
    }
    /// `POST ?name=` (`application/octet-stream`: an export `.zip`) → 201 `ImportSessionProfileResponse`.
    pub const IMPORT_PROFILE: &str = "/api/session-profiles/import";
}

/// The `/events` channel every Agent Profiles change is broadcast on.
pub const SESSION_PROFILES_CHANNEL: &str = "session-profiles";

rt::string_enum! {
    /// - `sessionProfile.changed` [`SessionProfileChangedPayload`]: created or changed; refetch when the revision differs from
    ///   the one held.
    /// - `sessionProfile.deleted` [`SessionProfileDeletedPayload`].
    /// - `sessionProfile.prepareStatus` [`SessionProfilePrepareStatusResponse`]: an agent's preparation state moved (published by
    ///   the preparation lifecycle).
    pub enum SessionProfileEventType {
        SessionProfileChanged = "sessionProfile.changed",
        SessionProfileDeleted = "sessionProfile.deleted",
        SessionProfilePrepareStatus = "sessionProfile.prepareStatus",
    }
}
default_is!(SessionProfileEventType::SessionProfileChanged);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileChangedPayload {
    pub profile_id: String,
    pub revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileDeletedPayload {
    pub profile_id: String,
}

rt::string_enum! {
    pub enum SessionProfileErrorCode {
        InvalidRequest = "INVALID_REQUEST",
        InvalidName = "INVALID_NAME",
        InvalidItem = "INVALID_ITEM",
        UnknownAgent = "UNKNOWN_AGENT",
        KindNotSupported = "KIND_NOT_SUPPORTED",
        ProfileNotFound = "PROFILE_NOT_FOUND",
        ProfileNameTaken = "PROFILE_NAME_TAKEN",
        ProfileUnreadable = "PROFILE_UNREADABLE",
        ItemNotFound = "ITEM_NOT_FOUND",
        ItemExists = "ITEM_EXISTS",
        ProfileConflict = "PROFILE_CONFLICT",
        ProfileNotReady = "PROFILE_NOT_READY",
        ProfileUnsupportedAgent = "PROFILE_UNSUPPORTED_AGENT",
        ConfigUnreadable = "CONFIG_UNREADABLE",
        WriteVerifyFailed = "WRITE_VERIFY_FAILED",
        ImportFailed = "IMPORT_FAILED",
        ImportNotFound = "IMPORT_NOT_FOUND",
        UploadTooLarge = "UPLOAD_TOO_LARGE",
        AgentNotInstalled = "AGENT_NOT_INSTALLED",
        ImportsUnavailable = "IMPORTS_UNAVAILABLE",
        WorkflowUsesChanged = "WORKFLOW_USES_CHANGED",
        SessionProfileError = "SESSION_PROFILE_ERROR",
    }
}
default_is!(SessionProfileErrorCode::InvalidRequest);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileErrorDetail {
    pub code: SessionProfileErrorCode,
    pub message: String,
}

/// Every refusal: `{error: {code, message}}` (the agent-profile and workflow routes' shape).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionProfileErrorBody {
    pub error: SessionProfileErrorDetail,
}

#[cfg(test)]
#[path = "session_profiles_test.rs"]
mod session_profiles_test;
