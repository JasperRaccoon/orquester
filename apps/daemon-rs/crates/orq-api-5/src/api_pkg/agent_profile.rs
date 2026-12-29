//! Port of packages/api/src/agent-profile.ts
//!
//! Agent profile (Settings > Agent config): the manager for each agent CLI's own global configuration: MCP servers, skills,
//! plugins, plugin marketplaces, hooks, slash commands and the global instruction file.
//!
//! The CLIs' own files are the only source of truth: the daemon reads them for every snapshot and writes them through each vendor's own
//! path. Nothing here is persisted by Orquester except the stash of items that have no native "off".
//!
//! Secret values (an MCP server's env and headers) never cross the wire: a view carries `{key, set: true}` and a draft sends a new
//! value, `keep`, or nothing.

use super::DaemonPointingReason;
use indexmap::IndexMap;
use rt::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::LazyLock;

// Agents and kinds

pub const AGENT_PROFILE_AGENTS: &[AgentProfileAgentId] = AgentProfileAgentId::ALL;

rt::string_enum! {
    /// One of [`AGENT_PROFILE_AGENTS`].
    pub enum AgentProfileAgentId { Claude = "claude", Codex = "codex", Grok = "grok", Opencode = "opencode" }
}
default_is!(AgentProfileAgentId::Claude);

/// TS `Record<AgentProfileAgentId, T>`: `TABLE[agent]`, `TABLE.get(agent)` or `TABLE.codex`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentProfileRecord<T> {
    pub claude: T,
    pub codex: T,
    pub grok: T,
    pub opencode: T,
}
impl<T> AgentProfileRecord<T> {
    /// An agent's entry.
    pub const fn get(&self, agent: AgentProfileAgentId) -> &T {
        match agent {
            AgentProfileAgentId::Claude => &self.claude,
            AgentProfileAgentId::Codex => &self.codex,
            AgentProfileAgentId::Grok => &self.grok,
            AgentProfileAgentId::Opencode => &self.opencode,
        }
    }
}
impl<T> std::ops::Index<AgentProfileAgentId> for AgentProfileRecord<T> {
    type Output = T;
    fn index(&self, agent: AgentProfileAgentId) -> &T {
        self.get(agent)
    }
}

/// Whether an unknown value is an [`AgentProfileAgentId`].
pub fn is_agent_profile_agent_id(value: &Value) -> bool {
    value.as_str().is_some_and(|text| AgentProfileAgentId::from_name(text).is_some())
}

pub static AGENT_PROFILE_AGENT_LABELS: AgentProfileRecord<&str> =
    AgentProfileRecord { claude: "Claude", codex: "Codex", grok: "Grok", opencode: "OpenCode" };

/// Every item kind but the instruction file, which is one document per agent, not a list.
pub const PROFILE_ITEM_KINDS: &[ProfileItemKind] = ProfileItemKind::ALL;

rt::string_enum! {
    /// One of [`PROFILE_ITEM_KINDS`].
    pub enum ProfileItemKind {
        Mcp = "mcp",
        Skill = "skill",
        Plugin = "plugin",
        Marketplace = "marketplace",
        Hook = "hook",
        Command = "command",
    }
}
default_is!(ProfileItemKind::Mcp);

rt::string_enum! {
    /// TS `"skill" | "command"`: the kinds that are a markdown document.
    pub enum ProfileDocumentKind { Skill = "skill", Command = "command" }
}
default_is!(ProfileDocumentKind::Skill);
impl From<ProfileDocumentKind> for ProfileItemKind {
    fn from(kind: ProfileDocumentKind) -> Self {
        match kind {
            ProfileDocumentKind::Skill => ProfileItemKind::Skill,
            ProfileDocumentKind::Command => ProfileItemKind::Command,
        }
    }
}

rt::string_enum! {
    /// TS `"mcp" | "skill" | "command"`: the kinds of [`PROFILE_COPYABLE_KINDS`].
    pub enum ProfileCopyableKind { Mcp = "mcp", Skill = "skill", Command = "command" }
}
default_is!(ProfileCopyableKind::Mcp);
impl From<ProfileCopyableKind> for ProfileItemKind {
    fn from(kind: ProfileCopyableKind) -> Self {
        match kind {
            ProfileCopyableKind::Mcp => ProfileItemKind::Mcp,
            ProfileCopyableKind::Skill => ProfileItemKind::Skill,
            ProfileCopyableKind::Command => ProfileItemKind::Command,
        }
    }
}

/// Whether an unknown value is a [`ProfileItemKind`].
pub fn is_profile_item_kind(value: &Value) -> bool {
    value.as_str().is_some_and(|text| ProfileItemKind::from_name(text).is_some())
}

/// A kind's name for one item and for several.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileItemKindLabel {
    pub one: &'static str,
    pub many: &'static str,
}
/// The type of [`PROFILE_ITEM_KIND_LABELS`].
pub struct ProfileItemKindLabels(());
/// `Record<ProfileItemKind, { one, many }>`: `PROFILE_ITEM_KIND_LABELS[kind].many`.
pub static PROFILE_ITEM_KIND_LABELS: ProfileItemKindLabels = ProfileItemKindLabels(());
impl std::ops::Index<ProfileItemKind> for ProfileItemKindLabels {
    type Output = ProfileItemKindLabel;
    fn index(&self, kind: ProfileItemKind) -> &ProfileItemKindLabel {
        match kind {
            ProfileItemKind::Mcp => &ProfileItemKindLabel { one: "MCP server", many: "MCP servers" },
            ProfileItemKind::Skill => &ProfileItemKindLabel { one: "Skill", many: "Skills" },
            ProfileItemKind::Plugin => &ProfileItemKindLabel { one: "Plugin", many: "Plugins" },
            ProfileItemKind::Marketplace => &ProfileItemKindLabel { one: "Marketplace", many: "Marketplaces" },
            ProfileItemKind::Hook => &ProfileItemKindLabel { one: "Hook", many: "Hooks" },
            ProfileItemKind::Command => &ProfileItemKindLabel { one: "Command", many: "Commands" },
        }
    }
}

/// The kinds each agent has, in the order the panel lists them.
pub static AGENT_PROFILE_KINDS: AgentProfileRecord<&[ProfileItemKind]> = {
    use ProfileItemKind::{Command, Hook, Marketplace, Mcp, Plugin, Skill};
    AgentProfileRecord {
        claude: &[Mcp, Skill, Plugin, Marketplace, Hook, Command],
        codex: &[Mcp, Skill, Plugin, Marketplace, Hook, Command],
        grok: &[Mcp, Skill, Plugin, Marketplace, Hook, Command],
        opencode: &[Mcp, Skill, Plugin, Command],
    }
};

/// The kinds the owner can create from the panel's "+ Add" menu. Codex commands are the deprecated `~/.codex/prompts/`
/// (listed read-only, deletable), so Codex cannot create one.
pub static AGENT_PROFILE_CREATABLE_KINDS: AgentProfileRecord<&[ProfileItemKind]> = {
    use ProfileItemKind::{Command, Hook, Marketplace, Mcp, Plugin, Skill};
    AgentProfileRecord {
        claude: &[Mcp, Skill, Plugin, Marketplace, Hook, Command],
        codex: &[Mcp, Skill, Plugin, Marketplace, Hook],
        grok: &[Mcp, Skill, Plugin, Marketplace, Hook, Command],
        opencode: &[Mcp, Skill, Plugin, Command],
    }
};

/// The kinds "Copy to…" moves between agents.
pub const PROFILE_COPYABLE_KINDS: &[ProfileItemKind] = &[ProfileItemKind::Mcp, ProfileItemKind::Skill, ProfileItemKind::Command];

rt::string_enum! {
    // Items and snapshots

    /// Where an item comes from.
    /// - `user`: the agent's own user-level item: editable, deletable.
    /// - `plugin`: shipped by an installed plugin (`pluginId`); managed through the plugin.
    /// - `inherited`: loaded from another agent's or a shared location (`ownerAgent`, or `~/.agents/skills` with no owner);
    ///   edit/delete belong to the owner.
    /// - `bundled`: shipped with the CLI (Codex's `.system` skills).
    /// - `orquester`: written by Orquester itself (the status hooks/plugin); locked.
    /// - `cli`: written and owned by the CLI (`synced/` dirs); locked.
    pub enum ProfileItemSourceType {
        User = "user",
        Plugin = "plugin",
        Inherited = "inherited",
        Bundled = "bundled",
        Orquester = "orquester",
        Cli = "cli",
    }
}
default_is!(ProfileItemSourceType::User);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileItemSource {
    pub r#type: ProfileItemSourceType,
    /// The badge text: "User", "Plugin · superpowers", "From Claude", "Shared · ~/.agents", "Orquester".
    pub label: String,
    /// For `inherited`: the agent that owns the item ("Manage in Claude").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_agent: Option<AgentProfileAgentId>,
    /// For `plugin`: the owning plugin's id as the agent names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
}

rt::string_enum! {
    /// [`ProfileItemWarning::action`].
    pub enum ProfileItemWarningAction { Trust = "trust", OpenFile = "open-file" }
}
default_is!(ProfileItemWarningAction::Trust);

/// A problem shown as an amber chip; `action` names the fix the panel offers.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileItemWarning {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<ProfileItemWarningAction>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, remote = "Self")]
pub struct ProfileItem {
    /// Stable, content-derived: `<kind>:<name>`; hooks `hook:<event>:<16 hex>`.
    pub id: String,
    pub kind: ProfileItemKind,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub enabled: bool,
    /// False for locked items and for inherited items the listing agent cannot disable natively.
    pub toggleable: bool,
    /// False for locked, inherited, plugin-provided, bundled and legacy items.
    pub editable: bool,
    pub deletable: bool,
    pub locked: bool,
    /// Off by stash rather than by a native flag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stashed: Option<bool>,
    pub source: ProfileItemSource,
    /// Display only: the file or directory the item lives in (a stash path while off by stash).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Content hash of the item and its on/off state; every mutation of the item carries it back.
    pub revision: String,
    pub warnings: Vec<ProfileItemWarning>,
    /// Kind-specific one-liners for the row: an MCP transport, a hook event, a plugin version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<IndexMap<String, String>>,
    /// The key order of the adapter that made the row, where it is not this one.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProfileItem);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, remote = "Self")]
pub struct ProfileInstructionsInfo {
    /// The global instruction file this agent loads, whether or not it exists yet.
    pub path: String,
    pub exists: bool,
    #[serde(with = "rt::serde_ext::int")]
    pub bytes: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub lines: i64,
    /// ISO time of the last modification; absent when the file does not exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<String>,
    /// Content hash; `PUT …/instructions` carries it back. `""` when the file does not exist.
    pub revision: String,
    /// e.g. a non-empty `AGENTS.override.md` shadows the file (Codex), a dead `GROK.md` exists (Grok).
    pub warnings: Vec<ProfileItemWarning>,
    /// Grok: the dead `~/.grok/GROK.md` the panel offers to migrate into `AGENTS.md`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub legacy_path: Option<String>,
    /// The key order of the adapter that made it, where it is not this one.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProfileInstructionsInfo);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileFileError {
    pub path: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentProfileSnapshot {
    pub agent: AgentProfileAgentId,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Hash over the whole snapshot; moves whenever anything in it moves (event dedupe only).
    pub revision: String,
    pub instructions: ProfileInstructionsInfo,
    pub items: Vec<ProfileItem>,
    /// Files the adapter could not parse: the snapshot is partial and writes to them are refused.
    pub file_errors: Vec<ProfileFileError>,
    /// ISO time the snapshot was read.
    pub read_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentProfileAgentSummary {
    pub agent: AgentProfileAgentId,
    pub installed: bool,
    pub counts: IndexMap<ProfileItemKind, i64>,
    /// Last, as the daemon answers it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// `GET /api/agent-profile`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentProfileOverviewResponse {
    pub agents: Vec<AgentProfileAgentSummary>,
}

// Editable details and drafts

/// An env or header entry as the daemon shows it: the key, never the value.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SecretEntryView {
    pub key: String,
    pub set: bool,
    /// The key is configured but its value is not stored (a profile made from an export): `keep` is refused, enter one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<bool>,
}
impl SecretEntryView {
    /// `{key, set: true}`.
    pub const fn new(key: String) -> Self {
        Self { key, set: true, missing: None }
    }
}

/// An env or header entry as the client sends it: a new value, or keep the current one. Absent = removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SecretEntryDraft {
    /// A new value.
    Value { key: String, value: String },
    /// `keep: true`: the current one.
    Keep { key: String, keep: bool },
}
impl SecretEntryDraft {
    /// The entry's key.
    pub fn key(&self) -> &str {
        match self {
            SecretEntryDraft::Value { key, .. } | SecretEntryDraft::Keep { key, .. } => key,
        }
    }
}

rt::string_enum! {
    pub enum McpTransport { Stdio = "stdio", Http = "http", Sse = "sse" }
}
default_is!(McpTransport::Stdio);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerView {
    pub name: String,
    pub transport: McpTransport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<Vec<SecretEntryView>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<Vec<SecretEntryView>>,
    /// Per-agent, non-secret extras ([`MCP_ADVANCED_FIELDS`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advanced: Option<Map<String, Value>>,
    /// boxes: in a chat whose project runs in a box, run this server INSIDE the box rather than on the
    /// host behind `orq-agent mcp-bridge`: for a server that must act on the box. Its env and header secrets then reach the
    /// box, in process env only. Absent = false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_in_box: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerDraft {
    pub name: String,
    pub transport: McpTransport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<Vec<SecretEntryDraft>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<Vec<SecretEntryDraft>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advanced: Option<Map<String, Value>>,
    /// boxes: see [`McpServerView::run_in_box`]. Absent: unchanged on update, false on create.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_in_box: Option<bool>,
}

/// A markdown item (skill, command): its YAML frontmatter and body. On update, frontmatter keys the draft does not mention
/// are kept as they are on disk; a key set to `null` is removed.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarkdownDocumentView {
    pub frontmatter: Map<String, Value>,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarkdownDocumentDraft {
    /// A skill's directory name / a command's path under `commands/` without `.md` (may contain one `/` level).
    pub name: String,
    pub frontmatter: Map<String, Value>,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HookView {
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_sec: Option<f64>,
}

/// A hook as the client sends it: the view's shape.
pub type HookDraft = HookView;

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginView {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// What the plugin ships, when the agent reports it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provides: Option<IndexMap<PluginProvidesKind, i64>>,
}

/// Claude, Codex, Grok: a plugin from a marketplace. OpenCode: an npm spec or a local file path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PluginInstallDraft {
    Marketplace { plugin: String, marketplace: String },
    Spec { spec: String },
}

rt::string_enum! {
    /// What a plugin can ship: the keys of [`PluginView::provides`].
    pub enum PluginProvidesKind { Skills = "skills", Commands = "commands", Hooks = "hooks", McpServers = "mcpServers", Agents = "agents" }
}

/// Where a marketplace comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum MarketplaceSource {
    Github {
        #[serde(default)]
        repo: String,
        #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
        ref_: Option<String>,
    },
    Git {
        #[serde(default)]
        url: String,
        #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
        ref_: Option<String>,
    },
    Path {
        #[serde(default)]
        path: String,
    },
}
impl Default for MarketplaceSource {
    /// What a missing `source` reads as.
    fn default() -> Self {
        MarketplaceSource::Path { path: String::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplaceView {
    pub name: String,
    pub source: MarketplaceSource,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub plugin_count: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplaceDraft {
    /// Optional: the agent derives one from the source when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub source: MarketplaceSource,
}

/// An item and its editable content, by the item's kind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ProfileItemDetail {
    Mcp {
        item: ProfileItem,
        mcp: McpServerView,
    },
    Skill {
        item: ProfileItem,
        document: MarkdownDocumentView,
        /// A skill's other files, relative to its directory (read-only in v1).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<Vec<String>>,
    },
    Command {
        item: ProfileItem,
        document: MarkdownDocumentView,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<Vec<String>>,
    },
    Hook {
        item: ProfileItem,
        hook: HookView,
    },
    Plugin {
        item: ProfileItem,
        plugin: PluginView,
    },
    Marketplace {
        item: ProfileItem,
        marketplace: MarketplaceView,
    },
}
impl ProfileItemDetail {
    /// The item, whatever its kind.
    pub fn item(&self) -> &ProfileItem {
        match self {
            ProfileItemDetail::Mcp { item, .. }
            | ProfileItemDetail::Skill { item, .. }
            | ProfileItemDetail::Command { item, .. }
            | ProfileItemDetail::Hook { item, .. }
            | ProfileItemDetail::Plugin { item, .. }
            | ProfileItemDetail::Marketplace { item, .. } => item,
        }
    }
    /// The `kind` tag.
    pub fn kind(&self) -> ProfileItemKind {
        match self {
            ProfileItemDetail::Mcp { .. } => ProfileItemKind::Mcp,
            ProfileItemDetail::Skill { .. } => ProfileItemKind::Skill,
            ProfileItemDetail::Command { .. } => ProfileItemKind::Command,
            ProfileItemDetail::Hook { .. } => ProfileItemKind::Hook,
            ProfileItemDetail::Plugin { .. } => ProfileItemKind::Plugin,
            ProfileItemDetail::Marketplace { .. } => ProfileItemKind::Marketplace,
        }
    }
}

/// An item as the client sends it, by kind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ProfileItemDraft {
    Mcp { mcp: McpServerDraft },
    Skill { document: MarkdownDocumentDraft },
    Command { document: MarkdownDocumentDraft },
    Hook { hook: HookDraft },
    Plugin { plugin: PluginInstallDraft },
    Marketplace { marketplace: MarketplaceDraft },
}
impl ProfileItemDraft {
    /// The `kind` tag.
    pub fn kind(&self) -> ProfileItemKind {
        match self {
            ProfileItemDraft::Mcp { .. } => ProfileItemKind::Mcp,
            ProfileItemDraft::Skill { .. } => ProfileItemKind::Skill,
            ProfileItemDraft::Command { .. } => ProfileItemKind::Command,
            ProfileItemDraft::Hook { .. } => ProfileItemKind::Hook,
            ProfileItemDraft::Plugin { .. } => ProfileItemKind::Plugin,
            ProfileItemDraft::Marketplace { .. } => ProfileItemKind::Marketplace,
        }
    }
}

rt::string_enum! {
    /// What a create/import/copy does when an item of that kind and name already exists.
    pub enum ProfileConflictPolicy { Fail = "fail", Replace = "replace", KeepBoth = "keep-both" }
}
default_is!(ProfileConflictPolicy::Fail);

// Requests and responses

/// `POST /api/agent-profile/:agent/items`
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum CreateProfileItemRequest {
    Draft {
        draft: ProfileItemDraft,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_conflict: Option<ProfileConflictPolicy>,
    },
    /// From a scan (`imports/git` or `imports/upload`): the refs to import.
    Import {
        import: ProfileImportPicks,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_conflict: Option<ProfileConflictPolicy>,
    },
}

/// The candidates of a scan to import.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileImportPicks {
    pub import_id: String,
    /// `ProfileImportCandidate.ref`s.
    pub picks: Vec<String>,
}

/// `PUT /api/agent-profile/:agent/items/:id`: plugins and marketplaces are not editable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProfileItemRequest {
    pub revision: String,
    pub draft: ProfileItemDraft,
}

/// `POST /api/agent-profile/:agent/items/:id/enabled`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetProfileItemEnabledRequest {
    pub revision: String,
    pub enabled: bool,
}

/// `POST /api/agent-profile/:agent/items/:id/trust`: Codex hooks only.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TrustProfileItemRequest {
    pub revision: String,
}

/// `POST /api/agent-profile/:agent/items/:id/copy`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyProfileItemRequest {
    pub to_agent: AgentProfileAgentId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<ProfileConflictPolicy>,
}

/// Every mutation answers the agent's fresh snapshot (for a copy: the TARGET agent's), the ids it created or changed, and
/// notes worth telling the owner ("Dropped frontmatter keys the target does not know: …", "OpenCode servers restart when
/// idle").
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileMutationResponse {
    pub snapshot: AgentProfileSnapshot,
    pub item_ids: Vec<String>,
    pub notes: Vec<String>,
}

/// `GET /api/agent-profile/:agent/instructions`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileInstructionsResponse {
    pub text: String,
    pub info: ProfileInstructionsInfo,
}

/// `PUT /api/agent-profile/:agent/instructions`: `revision` is the info's; `""` creates the file.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WriteProfileInstructionsRequest {
    pub text: String,
    pub revision: String,
}

/// `POST /api/agent-profile/:agent/instructions/migrate-legacy` (Grok's dead `GROK.md`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MigrateLegacyInstructionsRequest {
    pub revision: String,
}

/// One importable thing a scan found.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileImportCandidate {
    /// Opaque ref for `picks`: the path inside the scanned tree.
    pub r#ref: String,
    pub kind: ProfileDocumentKind,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Set when an item of that kind and name already exists on the agent.
    pub exists: bool,
}

/// `POST …/imports/git {url}` and `POST …/imports/upload?name=` (octet-stream body).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileImportScanResponse {
    pub import_id: String,
    pub candidates: Vec<ProfileImportCandidate>,
    /// e.g. "Skipped symlink skills/x", "3 files over the size cap were skipped".
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileImportGitRequest {
    pub url: String,
}

/// `GET /api/agent-profile/:agent/marketplaces/:name/plugins`
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplacePluginEntry {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub installed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarketplacePluginsResponse {
    pub plugins: Vec<MarketplacePluginEntry>,
}

/// TS `agentProfileRoutes`.
pub mod agent_profile_routes {
    use super::AgentProfileAgentId;
    use rt::uri::encode_uri_component as enc;

    pub const OVERVIEW: &str = "/api/agent-profile";
    pub fn snapshot(agent: AgentProfileAgentId) -> String {
        format!("/api/agent-profile/{agent}")
    }
    pub fn items(agent: AgentProfileAgentId) -> String {
        format!("{}/items", snapshot(agent))
    }
    pub fn item(agent: AgentProfileAgentId, id: &str) -> String {
        format!("{}/items/{}", snapshot(agent), enc(id))
    }
    pub fn item_enabled(agent: AgentProfileAgentId, id: &str) -> String {
        format!("{}/enabled", item(agent, id))
    }
    pub fn item_trust(agent: AgentProfileAgentId, id: &str) -> String {
        format!("{}/trust", item(agent, id))
    }
    pub fn item_copy(agent: AgentProfileAgentId, id: &str) -> String {
        format!("{}/copy", item(agent, id))
    }
    pub fn instructions(agent: AgentProfileAgentId) -> String {
        format!("{}/instructions", snapshot(agent))
    }
    pub fn instructions_migrate_legacy(agent: AgentProfileAgentId) -> String {
        format!("{}/instructions/migrate-legacy", snapshot(agent))
    }
    pub fn import_git(agent: AgentProfileAgentId) -> String {
        format!("{}/imports/git", snapshot(agent))
    }
    pub fn import_upload(agent: AgentProfileAgentId) -> String {
        format!("{}/imports/upload", snapshot(agent))
    }
    pub fn marketplace_plugins(agent: AgentProfileAgentId, marketplace: &str) -> String {
        format!("{}/marketplaces/{}/plugins", snapshot(agent), enc(marketplace))
    }
}

/// The `/events` channel every profile change is broadcast on.
pub const AGENT_PROFILE_CHANNEL: &str = "agent-profile";

/// `agentProfile.changed`: refetch the agent when `revision` differs from the one held.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentProfileChangedPayload {
    pub agent: AgentProfileAgentId,
    pub revision: String,
}

rt::string_enum! {
    pub enum AgentProfileErrorCode {
        InvalidRequest = "INVALID_REQUEST",
        PathNotContained = "PATH_NOT_CONTAINED",
        UnknownAgent = "UNKNOWN_AGENT",
        AgentNotInstalled = "AGENT_NOT_INSTALLED",
        KindNotSupported = "KIND_NOT_SUPPORTED",
        ItemNotFound = "ITEM_NOT_FOUND",
        ItemExists = "ITEM_EXISTS",
        ItemLocked = "ITEM_LOCKED",
        NotEditable = "NOT_EDITABLE",
        NotToggleable = "NOT_TOGGLEABLE",
        NotDeletable = "NOT_DELETABLE",
        InvalidName = "INVALID_NAME",
        InvalidItem = "INVALID_ITEM",
        ProfileConflict = "PROFILE_CONFLICT",
        ConfigUnreadable = "CONFIG_UNREADABLE",
        StashConflict = "STASH_CONFLICT",
        AgentCliFailed = "AGENT_CLI_FAILED",
        WriteVerifyFailed = "WRITE_VERIFY_FAILED",
        ImportNotFound = "IMPORT_NOT_FOUND",
        ImportFailed = "IMPORT_FAILED",
        UploadTooLarge = "UPLOAD_TOO_LARGE",
        AgentProfileError = "AGENT_PROFILE_ERROR",
    }
}
default_is!(AgentProfileErrorCode::InvalidRequest);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentProfileErrorDetail {
    pub code: AgentProfileErrorCode,
    pub message: String,
}

/// Every refusal: `{error: {code, message}}` (the workflow routes' shape).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentProfileErrorBody {
    pub error: AgentProfileErrorDetail,
}

rt::string_enum! {
    // Field catalogues (shared by the editors and the daemon's validation)

    pub enum ProfileFieldType {
        String = "string",
        Text = "text",
        Boolean = "boolean",
        Number = "number",
        StringList = "string-list",
    }
}
default_is!(ProfileFieldType::String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileFieldSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub r#type: ProfileFieldType,
    pub required: bool,
    pub placeholder: Option<&'static str>,
    pub help: Option<&'static str>,
}
const fn field(key: &'static str, label: &'static str, r#type: ProfileFieldType) -> ProfileFieldSpec {
    ProfileFieldSpec { key, label, r#type, required: false, placeholder: None, help: None }
}
const fn field_like(key: &'static str, label: &'static str, r#type: ProfileFieldType, placeholder: &'static str) -> ProfileFieldSpec {
    ProfileFieldSpec { placeholder: Some(placeholder), ..field(key, label, r#type) }
}

/// Skill and command names: lowercase words joined by hyphens, ≤ 64 (the strictest of the four CLIs).
pub static PROFILE_SKILL_NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| rt::re!(r"^[a-z0-9]+(-[a-z0-9]+)*$").clone());

pub const PROFILE_SKILL_NAME_MAX: usize = 64;

/// Grok's MCP server name rule, the strictest of the four; applied to every agent.
pub static PROFILE_MCP_NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| rt::re!(r"^[A-Za-z_][A-Za-z0-9_-]*$").clone());

pub const PROFILE_MCP_NAME_MAX: usize = 64;

/// A command's path: one optional directory level (`git/pr`), each segment a skill-style name.
pub static PROFILE_COMMAND_NAME_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| rt::re!(r"^[a-z0-9]+(-[a-z0-9]+)*(\/[a-z0-9]+(-[a-z0-9]+)*)?$").clone());

/// Whether every agent accepts `name` for an MCP server.
pub fn is_valid_mcp_server_name(name: &str) -> bool {
    rt::str16::len(name) <= PROFILE_MCP_NAME_MAX && PROFILE_MCP_NAME_PATTERN.test(name) && !name.ends_with('_')
}

/// Whether every agent accepts `name` for a skill.
pub fn is_valid_skill_name(name: &str) -> bool {
    rt::str16::len(name) <= PROFILE_SKILL_NAME_MAX && PROFILE_SKILL_NAME_PATTERN.test(name)
}

/// Whether `name` is a command's path: `review` or `git/pr`.
pub fn is_valid_command_name(name: &str) -> bool {
    rt::str16::len(name) <= PROFILE_SKILL_NAME_MAX * 2 + 1 && PROFILE_COMMAND_NAME_PATTERN.test(name)
}

const NAME: ProfileFieldSpec = ProfileFieldSpec { required: true, ..field("name", "Name", ProfileFieldType::String) };

const OPTIONAL_DESCRIPTION: ProfileFieldSpec = ProfileFieldSpec {
    help: Some("What it does and when to use it — the agent reads this to decide."),
    ..field("description", "Description", ProfileFieldType::Text)
};
const DESCRIPTION: ProfileFieldSpec = ProfileFieldSpec { required: true, ..OPTIONAL_DESCRIPTION };

/// The frontmatter fields the editor shows per agent and kind; any other key on disk is kept untouched.
pub static PROFILE_FRONTMATTER_FIELDS: AgentProfileRecord<ProfileFrontmatterFields> = {
    use ProfileFieldType::{Boolean, String, Text};
    AgentProfileRecord {
        claude: ProfileFrontmatterFields {
            skill: &[
                NAME,
                DESCRIPTION,
                field("when_to_use", "When to use", Text),
                field_like("argument-hint", "Argument hint", String, "[issue-number]"),
                field_like("allowed-tools", "Allowed tools", String, "Read, Grep, Bash(git *)"),
                field("model", "Model", String),
                field("disable-model-invocation", "Only when invoked by name", Boolean),
                field("user-invocable", "Show in the / menu", Boolean),
            ],
            command: &[
                OPTIONAL_DESCRIPTION,
                field("argument-hint", "Argument hint", String),
                field("allowed-tools", "Allowed tools", String),
                field("model", "Model", String),
                field("disable-model-invocation", "Only when invoked by name", Boolean),
            ],
        },
        codex: ProfileFrontmatterFields {
            skill: &[NAME, DESCRIPTION],
            command: &[OPTIONAL_DESCRIPTION, field("argument-hint", "Argument hint", String)],
        },
        grok: ProfileFrontmatterFields {
            skill: &[
                NAME,
                DESCRIPTION,
                field("when-to-use", "When to use", Text),
                field("argument-hint", "Argument hint", String),
                field("allowed-tools", "Allowed tools", String),
                field("model", "Model", String),
                field("disable-model-invocation", "Only when invoked by name", Boolean),
                field("user-invocable", "Show in the / menu", Boolean),
            ],
            command: &[OPTIONAL_DESCRIPTION, field("argument-hint", "Argument hint", String)],
        },
        opencode: ProfileFrontmatterFields {
            skill: &[NAME, DESCRIPTION, field("license", "License", String), field("compatibility", "Compatibility", String)],
            command: &[
                OPTIONAL_DESCRIPTION,
                field_like("agent", "Agent", String, "build"),
                field("model", "Model", String),
                field("subtask", "Run as a subtask", Boolean),
            ],
        },
    }
};

/// One agent's fields in [`PROFILE_FRONTMATTER_FIELDS`]: also `fields[kind]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileFrontmatterFields {
    pub skill: &'static [ProfileFieldSpec],
    pub command: &'static [ProfileFieldSpec],
}
impl std::ops::Index<ProfileDocumentKind> for ProfileFrontmatterFields {
    type Output = &'static [ProfileFieldSpec];
    fn index(&self, kind: ProfileDocumentKind) -> &&'static [ProfileFieldSpec] {
        match kind {
            ProfileDocumentKind::Skill => &self.skill,
            ProfileDocumentKind::Command => &self.command,
        }
    }
}

/// The fields of a Codex or Grok MCP server that name environment variables the CLI reads for it.
pub const MCP_ENV_REF_FIELDS: [&str; 3] = ["bearer_token_env_var", "env_http_headers", "env_vars"];

/// The environment variable names an MCP server's `advanced` settings refer to.
pub fn mcp_env_refs(config: &Map<String, Value>) -> Vec<String> {
    let names = |value: &Value| match value {
        Value::Array(entries) => entries.clone(),
        Value::Object(entries) => entries.values().cloned().collect(),
        name => vec![name.clone()],
    };
    let values = MCP_ENV_REF_FIELDS.iter().filter_map(|field| config.get(*field)).flat_map(names);
    values.filter_map(|name| name.as_str().map(str::to_owned)).collect()
}

/// The per-agent, non-secret MCP fields under the editor's "Advanced" disclosure.
pub static MCP_ADVANCED_FIELDS: AgentProfileRecord<&[ProfileFieldSpec]> = {
    use ProfileFieldType::{Boolean, Number, String, StringList};
    AgentProfileRecord {
        claude: &[field("timeout", "Timeout (ms)", Number)],
        codex: &[
            field("startup_timeout_sec", "Startup timeout (s)", Number),
            field("tool_timeout_sec", "Tool timeout (s)", Number),
            field("enabled_tools", "Only these tools", StringList),
            field("disabled_tools", "Never these tools", StringList),
            field("bearer_token_env_var", "Bearer token env var", String),
            field("required", "Fail the session if it cannot start", Boolean),
        ],
        grok: &[
            field("startup_timeout_sec", "Startup timeout (s)", Number),
            field("tool_timeout_sec", "Tool timeout (s)", Number),
            field("bearer_token_env_var", "Bearer token env var", String),
        ],
        opencode: &[field("timeout", "Timeout (ms)", Number)],
    }
};

/// The MCP transports each agent accepts.
pub static MCP_TRANSPORTS: AgentProfileRecord<&[McpTransport]> = AgentProfileRecord {
    claude: &[McpTransport::Stdio, McpTransport::Http, McpTransport::Sse],
    codex: &[McpTransport::Stdio, McpTransport::Http],
    grok: &[McpTransport::Stdio, McpTransport::Http, McpTransport::Sse],
    opencode: &[McpTransport::Stdio, McpTransport::Http],
};

/// The hook events each agent fires (the editor's list; the daemon refuses any other).
/// OpenCode has none (TS leaves the key out).
pub static PROFILE_HOOK_EVENTS: AgentProfileRecord<&[&str]> = AgentProfileRecord {
    claude: &[
        "SessionStart",
        "SessionEnd",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PermissionRequest",
        "Notification",
        "Stop",
        "SubagentStop",
        "PreCompact",
    ],
    codex: &[
        "SessionStart",
        "SessionEnd",
        "UserPromptSubmit",
        "PreToolUse",
        "PermissionRequest",
        "PostToolUse",
        "PreCompact",
        "PostCompact",
        "SubagentStart",
        "SubagentStop",
        "Stop",
        "Interrupt",
    ],
    grok: &[
        "SessionStart",
        "SessionEnd",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
        "PermissionDenied",
        "Notification",
        "Stop",
        "StopFailure",
        "StopCancelled",
        "SubagentStart",
        "SubagentStop",
        "PreCompact",
        "PostCompact",
    ],
    opencode: &[],
};

/// Events whose matcher every agent ignores: the editor hides the matcher field for them. SessionEnd and Notification keep
/// theirs (Codex hashes a SessionEnd matcher into its hook trust; Claude matches Notification by type).
pub const PROFILE_HOOK_EVENTS_WITHOUT_MATCHER: &[&str] = &["UserPromptSubmit", "Stop", "Interrupt"];

rt::string_enum! {
    /// [`ProfilePreviewFile::flag`].
    pub enum ProfilePreviewFileFlag { Binary = "binary", Executable = "executable", Symlink = "symlink" }
}
default_is!(ProfilePreviewFileFlag::Binary);

// Approval-card reads What an `edit_agent_profile` approval card reads: an item's
// files in full, an import scan's picked items in full with the repository's commit, and a marketplace plugin's contents,
// `provides` and commit: each with SHA-256 content hashes the card pins and the write re-verifies (`PREVIEW_STALE`). Both
// transports, bearer on HTTP, except the socket-only daemon-pointing check. What is and is not guaranteed about secrets: The
// values of the agents' OWN MCP servers (env, headers in their config files) never appear in these responses;
// `provides.mcpServers` names a plugin's env/header KEYS only. File contents ARE returned in full: an item's files, an
// import's files, a plugin's files — whatever they hold, because the card must show what will be installed. A file a plugin
// or a repository ships with a credential in it (a `.mcp.json` header) is shown as it is. The daemon-pointing check's REQUEST
// carries candidate values (it is socket-only); its response is the reason alone.

/// One file a preview shows. `text` is present for a UTF-8 text file (no NUL) within the read cap.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfilePreviewFile {
    /// Relative to the item's (plugin's, candidate's) directory, `/`-separated.
    pub path: String,
    #[serde(with = "rt::serde_ext::int")]
    pub size: i64,
    pub sha256: String,
    /// `executable`: exec bit, shebang, or ELF / Mach-O / PE magic; `binary`: not UTF-8 text; `symlink`: never followed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flag: Option<ProfilePreviewFileFlag>,
    /// A symlink's target text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// A directory's files, or `complete: false` when it holds more than the read caps allow.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfilePreviewTree {
    pub files: Vec<ProfilePreviewFile>,
    pub complete: bool,
}

/// `GET agentProfilePreviewRoutes.itemFiles(agent, id)`: a skill's, command's or installed plugin's files, read now.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileItemFilesResponse {
    pub item_id: String,
    pub revision: String,
    /// After what the item is: the key order the daemon answers in.
    #[serde(flatten)]
    pub tree: ProfilePreviewTree,
    /// An installed plugin: what it ships (as [`ProfilePluginPreviewResponse::provides`]); absent when the plugin is one file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provides: Option<ProfilePluginProvides>,
    /// An installed plugin whose files cannot be read (its cache is missing or empty): why. `files` is then empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<String>,
}
rt::extends!(ProfileItemFilesResponse.tree: ProfilePreviewTree);

/// `GET agentProfilePreviewRoutes.importDetail(agent, importId)`: what a scan found, in full.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileImportDetailResponse {
    pub import_id: String,
    /// Git scans: the URL with any credentials replaced by `***`; uploads: the file name.
    pub source: ProfileImportSource,
    /// Each candidate as it will be imported: its main document (`SKILL.md` / the command file) with the frontmatter already
    /// mapped for the target agent; `notes` name what the mapping dropped.
    pub candidates: Vec<ProfileImportDetailCandidate>,
}

/// One MCP server a plugin ships: its command line or URL, and its env / header KEYS.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfilePluginMcpServer {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub env_keys: Vec<String>,
    pub header_keys: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfilePluginHook {
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    pub command: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfilePluginProvides {
    pub skills: Vec<String>,
    pub commands: Vec<String>,
    pub agents: Vec<String>,
    pub hooks: Vec<ProfilePluginHook>,
    pub mcp_servers: Vec<ProfilePluginMcpServer>,
}

/// `GET agentProfilePreviewRoutes.pluginPreview(agent, marketplace, plugin)`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfilePluginPreviewResponse {
    pub marketplace: String,
    pub plugin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The commit the marketplace checkout is at; null when it is not a git checkout.
    pub commit: Option<String>,
    /// The plugin's directory does not lie inside the marketplace checkout (realpaths): its files are shown, but `commit`
    /// does not pin them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outside_checkout: Option<bool>,
    /// `local`: the plugin's files as they will be installed. `remote`: the marketplace names a source outside its checkout
    /// (fetched by the CLI at install). `unavailable`: this agent's marketplaces cannot be inspected before installing.
    pub source: ProfilePluginPreviewSource,
    pub provides: ProfilePluginProvides,
}

/// `POST` (socket-only): would this MCP definition reach this daemon's `/mcp`? The values may hold a credential: the daemon
/// compares them with its verifier and answers the reason only. `envRefs`: names of environment variables the server's
/// credential is read from ([`mcp_env_refs`]). `id`: the item's current values (read daemon-side) are checked too.
/// `transportSwitched`: the item moves between stdio and remote, so of its current values only its environment references remain.
/// `replaced`: what an update writes over or removes, so the item's current values there are left out.
pub const DAEMON_MCP_SERVERS_CHECK_ROUTE: &str = "/api/agent-profile/daemon-mcp-servers/check";

/// The parts of an MCP item an update replaces: the keys of its maps it names, and its arguments and command.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonMcpReplaced {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub advanced: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub args: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub command: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonMcpCheckRequest {
    pub agent: AgentProfileAgentId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_refs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport_switched: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced: Option<DaemonMcpReplaced>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DaemonMcpCheckResponse {
    pub reason: Option<DaemonPointingReason>,
}

/// Names an earlier change of the same `edit_agent_profile` batch writes first, by kind: a later keep-both counts them as
/// taken, as they will be on disk by then. Sent as the `taken` query parameter, JSON-encoded.
pub type ProfileTakenNames = IndexMap<ProfileCopyableKind, Vec<String>>;

/// `GET agentProfilePreviewRoutes.keepBothName(agent)?kind=&name=[&taken=]`: what a keep-both create lands on, by the agent's
/// own naming.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileKeepBothNameResponse {
    pub name: String,
}

/// `GET agentProfilePreviewRoutes.copyPreview(agent, id)?toAgent=&onConflict=[&taken=]`: the item as the copy will write it.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileCopyPreviewResponse {
    pub item_id: String,
    pub revision: String,
    pub kind: ProfileCopyableKind,
    /// The name it is written under on the target (converted; keep-both suffix applied).
    pub name: String,
    /// What the conversion changed or dropped.
    pub notes: Vec<String>,
    /// A skill's or command's files as written there (a skill's `SKILL.md` carries `name`); absent for an MCP server. Last, as the daemon
    /// answers it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<ProfilePreviewTree>,
}

/// TS `agentProfilePreviewRoutes`.
pub mod agent_profile_preview_routes {
    use super::AgentProfileAgentId;
    use super::agent_profile_routes::{item, snapshot};
    use rt::uri::encode_uri_component as enc;

    /// Query: `kind`, `name`.
    pub fn keep_both_name(agent: AgentProfileAgentId) -> String {
        format!("{}/names/keep-both", snapshot(agent))
    }
    /// Query: `toAgent`, `onConflict`.
    pub fn copy_preview(agent: AgentProfileAgentId, id: &str) -> String {
        format!("{}/copy-preview", item(agent, id))
    }
    pub fn item_files(agent: AgentProfileAgentId, id: &str) -> String {
        format!("{}/files", item(agent, id))
    }
    pub fn import_detail(agent: AgentProfileAgentId, import_id: &str) -> String {
        format!("{}/imports/{}", snapshot(agent), enc(import_id))
    }
    pub fn plugin_preview(agent: AgentProfileAgentId, marketplace: &str, plugin: &str) -> String {
        format!("{}/marketplaces/{}/plugins/{}", snapshot(agent), enc(marketplace), enc(plugin))
    }
}

/// [`ProfileImportDetailResponse::source`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ProfileImportSource {
    Git {
        url: String,
        #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
        ref_: Option<String>,
        commit: Option<String>,
    },
    Upload {
        name: String,
    },
}
impl Default for ProfileImportSource {
    /// What a missing `source` reads as.
    fn default() -> Self {
        ProfileImportSource::Upload { name: String::new() }
    }
}

/// One of [`ProfileImportDetailResponse::candidates`]: what it is, then its files (the key order the daemon answers in).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileImportDetailCandidate {
    pub r#ref: String,
    pub kind: ProfileDocumentKind,
    pub name: String,
    pub exists: bool,
    #[serde(flatten)]
    pub tree: ProfilePreviewTree,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<String>>,
    /// `?onConflict=keep-both`: the name the import will write (`name` itself when free); the shown `SKILL.md` carries it. Computed in
    /// pick order (`?picks=`, JSON) over `?taken=`, as the import writes them one after another; only picked candidates carry it when
    /// `picks` is given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written_name: Option<String>,
}
rt::extends!(ProfileImportDetailCandidate.tree: ProfilePreviewTree);

/// [`ProfilePluginPreviewResponse::source`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ProfilePluginPreviewSource {
    /// The plugin's files as they will be installed.
    Local(ProfilePreviewTree),
    /// The marketplace names a source outside its checkout (fetched by the CLI at install).
    Remote {
        description: String,
        /// Not in TS's type, but on the wire: the daemon answers the adapter's own `PluginSourceLocation.source`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fetch: Option<Value>,
    },
    /// This agent's marketplaces cannot be inspected before installing.
    Unavailable { reason: String },
}
impl Default for ProfilePluginPreviewSource {
    /// What a missing `source` reads as.
    fn default() -> Self {
        ProfilePluginPreviewSource::Unavailable { reason: String::new() }
    }
}
