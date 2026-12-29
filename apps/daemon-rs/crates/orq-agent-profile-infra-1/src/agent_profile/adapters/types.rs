//! Port of apps/daemon/src/agent-profile/adapters/types.ts
//!
//! The seam between the agent profile service and each agent's adapter. An adapter holds ALL of one agent's format
//! knowledge: nothing else reads or writes that agent's files. The service owns the per-agent mutation queue, revisions,
//! installed/version detection, change detection and events; it calls an adapter only from inside that agent's queue, so an adapter
//! never sees two of its own mutations at once.
//!
//! Every mutation re-reads what it needs from disk first, checks the item's `revision` (a stale one fails with
//! `profile_errors::conflict()`), writes through the realpath of the daemon user's own home (never through a managed account home's
//! symlink), and returns what it created/changed plus notes for the owner.
//!
//! An adapter's errors never carry a secret value: the service logs their messages.
use crate::agent_profile::infra::frontmatter::Frontmatter;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AgentProfileAgentId, MarketplacePluginEntry, McpTransport, ProfileConflictPolicy, ProfileCopyableKind, ProfileFileError,
    ProfileInstructionsInfo, ProfileInstructionsResponse, ProfileItem, ProfileItemDetail, ProfileItemDraft, ProfileItemSource,
    ProfileItemSourceType, ProfileItemWarning, ProfileItemWarningAction,
};
use rt::LocalBoxFuture;
use rt::date::Date;
use rt::json::{Map, Value};
use serde::{Deserialize, Serialize};
use std::rc::Rc;

/// The daemon user's own agent homes, resolved once at boot (global only).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AgentHomes {
    /// `$HOME` of the daemon user.
    pub home: String,
    /// `~/.claude` (or `$CLAUDE_CONFIG_DIR` of the daemon itself).
    pub claude_dir: String,
    /// `~/.claude.json`: beside `claude_dir`'s parent unless `CLAUDE_CONFIG_DIR` moved it.
    pub claude_json: String,
    /// `~/.codex` (or `$CODEX_HOME`).
    pub codex_home: String,
    /// `~/.grok` (or `$GROK_HOME`).
    pub grok_home: String,
    /// `~/.config/opencode` (or `$XDG_CONFIG_HOME/opencode`), the global dir. `$OPENCODE_CONFIG_DIR` is loaded in addition to it,
    /// never instead.
    pub opencode_dir: String,
    /// `~/.agents/skills`: the shared skills root Codex, Grok and OpenCode read.
    pub agents_skills_dir: String,
}

/// TS `ProfileAdapterContext["logger"]`.
pub trait ProfileLogger {
    fn info(&self, message: &str);
    fn warn(&self, message: &str);
}

/// What every adapter is constructed with.
#[derive(Clone)]
pub struct ProfileAdapterContext {
    pub homes: AgentHomes,
    /// `<appdir>`: the agent profile's own state lives under `agent_profile_dir(appdir)`.
    pub appdir: String,
    /// The agent's CLI binary as the registry resolved it; `None` when not installed.
    pub bin: Option<String>,
    /// The managed account homes of this agent's family (`<appdir>/daemon/agent-accounts/<family>/<id>/home`): Codex needs them to
    /// write `hooks.state` for every path a hook is seen from.
    pub account_homes: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<Vec<String>>>>,
    pub logger: Rc<dyn ProfileLogger>,
    pub now: Rc<dyn Fn() -> Date>,
}

/// What `snapshot()` answers; the service adds `agent`, `installed`, `version`, `revision`, `read_at`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct AdapterSnapshot {
    pub instructions: ProfileInstructionsInfo,
    pub items: Vec<ProfileItem>,
    pub file_errors: Vec<ProfileFileError>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AdapterMutationResult {
    /// Ids created or changed (a rename changes the id).
    pub item_ids: Vec<String>,
    pub notes: Vec<String>,
}

/// An item lifted out of one agent for another: the daemon-internal form a copy or an import travels in. It carries real
/// secret values: it is NEVER serialized to a client, a log or an event.
#[derive(Clone, Debug, PartialEq)]
pub enum PortableItem {
    Skill {
        name: String,
        /// A directory holding `SKILL.md` and the skill's other files; owned by the caller.
        dir: String,
    },
    Command {
        /// `git/pr` style.
        name: String,
        frontmatter: Frontmatter,
        body: String,
    },
    Mcp { server: PortableMcpServer },
}
impl PortableItem {
    /// `item.kind`.
    pub fn kind(&self) -> ProfileCopyableKind {
        match self {
            Self::Skill { .. } => ProfileCopyableKind::Skill,
            Self::Command { .. } => ProfileCopyableKind::Command,
            Self::Mcp { .. } => ProfileCopyableKind::Mcp,
        }
    }
    /// The item's name, the server's for an MCP server.
    pub fn name(&self) -> &str {
        match self {
            Self::Skill { name, .. } | Self::Command { name, .. } => name,
            Self::Mcp { server } => &server.name,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct PortableMcpServer {
    pub name: String,
    pub transport: McpTransport,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub cwd: Option<String>,
    /// Real values.
    pub env: Option<IndexMap<String, String>>,
    pub url: Option<String>,
    /// Real values.
    pub headers: Option<IndexMap<String, String>>,
    /// The source agent's own non-secret extras (`MCP_ADVANCED_FIELDS` keys); the converter maps them.
    pub advanced: Option<Map<String, Value>>,
}

/// One name [`ProfileAdapter::keep_both_names`] resolves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeepBothRequest {
    pub kind: ProfileCopyableKind,
    pub name: String,
}

/// Names already claimed, by kind (an absent kind is an empty list).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct KeepBothTaken {
    pub mcp: Vec<String>,
    pub skill: Vec<String>,
    pub command: Vec<String>,
}

/// A remote plugin source a git clone can fetch (Agent Profiles copy a plugin into a profile's own cache): the repository, its branch
/// or tag, the plugin's folder inside it, or, with `catalog_plugin`, the clone is a MARKETPLACE whose catalogue names the plugin's folder.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginFetchSource {
    pub url: String,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub ref_: Option<String>,
    /// `/`-separated, inside the clone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_plugin: Option<String>,
}

/// TS `PluginSourceLocation["source"]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PluginSource {
    Local {
        dir: String,
    },
    Remote {
        description: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fetch: Option<PluginFetchSource>,
    },
}

/// [`ProfileAdapter::plugin_source`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginSourceLocation {
    /// The marketplace's checkout (its commit is pinned on the card); `None` for a remote-only catalog.
    pub marketplace_dir: Option<String>,
    pub version: Option<String>,
    /// What the marketplace's catalogue entry declares of the plugin itself: `plugin.json` fields, and its `strict` (Claude:
    /// `merge_entry_manifest`); `onlyListedSkills`: see `remove_unlisted_skills`. May hold secrets (an inline server's `env`).
    pub entry: Option<Map<String, Value>>,
    pub source: PluginSource,
}

/// The future of a method an adapter may not have.
pub type AdapterFuture<'a, T> = LocalBoxFuture<'a, rt::Result<T>>;

/// One agent's adapter.
///
/// The methods TS marks optional (`trust?`, …) return `Option<AdapterFuture>`: `None` is the method being undefined. `Some` must be
/// answered without doing any work outside the returned future (`Some(Box::pin(async move { … }))`), so a caller may call the method
/// only to see whether it exists and drop the future.
#[async_trait(?Send)]
pub trait ProfileAdapter {
    /// `adapter.agent`.
    fn agent(&self) -> AgentProfileAgentId;

    /// Every item and the instructions info, read from disk now. Never fails for one bad file: it lands in `file_errors`.
    async fn snapshot(&self) -> rt::Result<AdapterSnapshot>;

    /// The editable detail of one item (secrets masked).
    async fn read_item(&self, id: &str) -> rt::Result<ProfileItemDetail>;

    async fn create(&self, draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult>;

    async fn update(&self, id: &str, revision: &str, draft: ProfileItemDraft) -> rt::Result<AdapterMutationResult>;

    async fn set_enabled(&self, id: &str, revision: &str, enabled: bool) -> rt::Result<AdapterMutationResult>;

    async fn remove(&self, id: &str, revision: &str) -> rt::Result<AdapterMutationResult>;

    /// Codex hooks only; other adapters leave it undefined.
    fn trust<'a>(&'a self, id: &'a str, revision: &'a str) -> Option<AdapterFuture<'a, AdapterMutationResult>> {
        None
    }

    async fn read_instructions(&self) -> rt::Result<ProfileInstructionsResponse>;

    /// `revision` is the info's; `""` means "the file must not exist yet".
    async fn write_instructions(&self, text: &str, revision: &str) -> rt::Result<AdapterMutationResult>;

    /// Grok only: fold the dead `GROK.md` into `AGENTS.md` and remove it.
    fn migrate_legacy_instructions<'a>(&'a self, revision: &'a str) -> Option<AdapterFuture<'a, AdapterMutationResult>> {
        None
    }

    /// The plugins a marketplace offers (Claude, Codex, Grok).
    fn list_marketplace_plugins<'a>(&'a self, marketplace: &'a str) -> Option<AdapterFuture<'a, Vec<MarketplacePluginEntry>>> {
        None
    }

    /// Where a marketplace plugin's files are BEFORE it is installed (approval-card previews): a directory
    /// inside the marketplace's checkout, or a source the CLI fetches at install. Read-only; an adapter without it cannot show a
    /// plugin before installing.
    fn plugin_source<'a>(&'a self, marketplace: &'a str, plugin: &'a str) -> Option<AdapterFuture<'a, PluginSourceLocation>> {
        None
    }

    /// The names creates, imports or copies land on with `on_conflict: KeepBoth`, in order, each the name itself when it is free,
    /// computed by the very naming code the writes run (approval cards show and pin them). The requests are named one after another
    /// as the writes happen: each name given counts as taken for the next. `also_taken`: names an earlier change of the same batch
    /// writes first. The agent's state is read once per call. Read-only.
    fn keep_both_names<'a>(
        &'a self,
        requests: &'a [KeepBothRequest],
        also_taken: Option<&'a KeepBothTaken>,
    ) -> Option<AdapterFuture<'a, Vec<String>>> {
        None
    }

    /// Lift a copyable item (`PROFILE_COPYABLE_KINDS`) out, real secret values included. Caller owns any temp dir.
    async fn export_item(&self, id: &str) -> rt::Result<PortableItem>;

    /// Write a portable item already converted for this agent (names valid, frontmatter mapped).
    async fn import_item(&self, item: PortableItem, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult>;

    /// Files and directories whose change means the snapshot may have moved. The service resolves and watches their realpaths.
    fn watch_paths(&self) -> Vec<String>;

    /// Release anything long-lived (a codex app-server). Nothing to do for an adapter that leaves it undefined.
    async fn close(&self) -> rt::Result<()> {
        Ok(())
    }
}

pub fn item_source(r#type: ProfileItemSourceType, label: impl Into<String>) -> ProfileItemSource {
    ProfileItemSource { r#type, label: label.into(), ..Default::default() }
}
pub fn user_source() -> ProfileItemSource {
    item_source(ProfileItemSourceType::User, "User")
}
pub fn warning(code: &str, message: impl Into<String>) -> ProfileItemWarning {
    ProfileItemWarning { code: code.to_owned(), message: message.into(), action: None }
}
/// A warning whose fix is opening the file.
pub fn open_file_warning(code: &str, message: impl Into<String>) -> ProfileItemWarning {
    ProfileItemWarning { action: Some(ProfileItemWarningAction::OpenFile), ..warning(code, message) }
}
/// An item's `meta` without the undefined entries.
pub fn meta<const N: usize>(entries: [(&str, Option<String>); N]) -> Option<IndexMap<String, String>> {
    Some(entries.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))).collect())
}
