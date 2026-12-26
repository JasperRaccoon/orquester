//! Port of apps/daemon/src/mcp/tools/agent-profile-preview.ts
//!
//! `edit_agent_profile`'s batch: the change model, its validation (before any card), the daemon reads a card needs, the card itself
//! (unified MCP design 2026-10-15 §7.1) and the pins that make what was approved what runs (§7.2).
//!
//! - **Validation first.** Every change of the batch is checked for its action's fields, the agent's creatable kinds, duplicates (one
//!   change per item; one instruction write) and `{ask: true}` (chat callers only: an external caller has no card to type it in) before
//!   anything is read or shown: a bad batch is `INVALID_ARGUMENT`, never a card.
//! - **Complete previews.** A skill or command is shown as its whole file; every other file of an item, an import pick or a plugin in
//!   full when it is text, else (and when executable) as a flagged `file` with size and SHA-256. A plugin lists what it `provides`
//!   (skills, commands, agents, hooks with their commands, MCP servers with their command lines) and the commit its marketplace is at; an
//!   instruction write is a unified diff against the current text. A tree too large to read whole is `PREVIEW_TOO_LARGE`, never shown in
//!   part.
//! - **Secrets.** MCP `env` / `headers` values are `string | null | {ask: true}`: an asked value is a masked card field
//!   (`c<i>.env.<KEY>`) the user types; the agent never sees it. Plain values that look like secrets are flagged on the card.
//! - **Daemon-pointing.** An MCP server the change would leave pointing at this daemon's `/mcp` (bearer or URL, `daemon_mcp.rs`) is
//!   flagged in red.
//! - **Pins.** Every revision, file-tree digest and commit the preview read is pinned (`c<i>.revision`, `c<i>.files`, `c<i>.commit`,
//!   `instructions.revision`); [`verify_pins`] re-reads them immediately before the first write and refuses `PREVIEW_STALE` on any
//!   mismatch.
//!
//! Pure: reaches the daemon only through `DaemonApi` (the catalog's import-graph rule).
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AgentProfileAgentId, AgentProfileOverviewResponse, AgentProfileRecord, AgentProfileSnapshot, CopyProfileItemRequest, CreateProfileItemRequest,
    DAEMON_MCP_SERVERS_CHECK_ROUTE, DaemonMcpCheckRequest, DaemonMcpCheckResponse, DaemonPointingReason, MarketplacePluginsResponse,
    MarketplaceSource, McpTransport, ProfileConflictPolicy, ProfileCopyPreviewResponse, ProfileCopyableKind, ProfileDocumentKind,
    ProfileImportDetailResponse, ProfileImportGitRequest, ProfileImportScanResponse, ProfileInstructionsResponse, ProfileItem, ProfileItemDetail,
    ProfileItemDraft, ProfileItemFilesResponse, ProfileItemKind, ProfileKeepBothNameResponse, ProfileMutationResponse, ProfilePluginPreviewResponse,
    ProfilePreviewTree, ProfileTakenNames, SetProfileItemEnabledRequest, TrustProfileItemRequest, UpdateProfileItemRequest,
    WriteProfileInstructionsRequest, agent_profile_preview_routes, agent_profile_routes,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error};
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalPreview, ScopeContext, ToolCaller};
use rt::{Result, json};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub type Agent = AgentProfileAgentId;

/// The CLIs as a card names them.
pub static CLI_LABELS: AgentProfileRecord<&str> = AgentProfileRecord { claude: "Claude Code", codex: "Codex", grok: "Grok", opencode: "OpenCode" };

// The change model (as the tool's schema parses it)

pub const PROFILE_ACTIONS: &[ProfileAction] = ProfileAction::ALL;

rt::string_enum! {
    /// One of [`PROFILE_ACTIONS`].
    pub enum ProfileAction {
        Create = "create",
        Update = "update",
        Enable = "enable",
        Disable = "disable",
        Delete = "delete",
        Copy = "copy",
        TrustHook = "trust_hook",
        WriteInstructions = "write_instructions",
        ImportScan = "import_scan",
        ImportPick = "import_pick",
    }
}

/// An env / header value: a string, `null` (remove; update only), or `{ask: true}` (typed in the card).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SecretInput {
    Value(String),
    /// `null`.
    Remove,
    /// The schema lets `true` through only.
    Ask { ask: bool },
}

impl SecretInput {
    /// `{ask: true}`.
    pub const ASK: Self = Self::Ask { ask: true };

    /// The plain value the agent wrote.
    pub fn as_value(&self) -> Option<&str> {
        match self {
            Self::Value(value) => Some(value),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct McpChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<McpTransport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// `Some(None)`: `null`.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<IndexMap<String, SecretInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<IndexMap<String, SecretInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advanced: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DocumentChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontmatter: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// `Some(None)`: `null`.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub matcher: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// `Some(None)`: `null`.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub timeout_sec: Option<Option<f64>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marketplace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<String>,
}

/// `{type: "github", repo, ref?} | {type: "git", url, ref?} | {type: "path", path}`, as the draft carries it.
pub type MarketplaceSourceInput = MarketplaceSource;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketplaceChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub source: MarketplaceSourceInput,
}

/// One change of a batch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileChange {
    pub action: ProfileAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<DocumentChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<DocumentChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook: Option<HookChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marketplace: Option<MarketplaceChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_agent: Option<Agent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<ProfileConflictPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picks: Option<Vec<String>>,
}

impl ProfileChange {
    /// `{ action }`.
    pub const fn new(action: ProfileAction) -> Self {
        Self {
            action,
            id: None,
            revision: None,
            mcp: None,
            skill: None,
            command: None,
            hook: None,
            plugin: None,
            marketplace: None,
            to_agent: None,
            on_conflict: None,
            text: None,
            url: None,
            import_id: None,
            picks: None,
        }
    }

    /// `change[kind] !== undefined`.
    pub const fn has(&self, kind: ProfileItemKind) -> bool {
        match kind {
            ProfileItemKind::Mcp => self.mcp.is_some(),
            ProfileItemKind::Skill => self.skill.is_some(),
            ProfileItemKind::Command => self.command.is_some(),
            ProfileItemKind::Hook => self.hook.is_some(),
            ProfileItemKind::Plugin => self.plugin.is_some(),
            ProfileItemKind::Marketplace => self.marketplace.is_some(),
        }
    }

    /// `change[kind]` of a markdown kind.
    pub const fn document(&self, kind: ProfileDocumentKind) -> Option<&DocumentChange> {
        match kind {
            ProfileDocumentKind::Skill => self.skill.as_ref(),
            ProfileDocumentKind::Command => self.command.as_ref(),
        }
    }
}

/// The kind objects a change may carry, in the order they are looked for.
pub const KIND_KEYS: &[ProfileItemKind] = &[
    ProfileItemKind::Mcp,
    ProfileItemKind::Skill,
    ProfileItemKind::Command,
    ProfileItemKind::Hook,
    ProfileItemKind::Plugin,
    ProfileItemKind::Marketplace,
];

/// Whether a value is left to the user (`{ask: true}`).
pub const fn is_ask(value: &SecretInput) -> bool {
    matches!(value, SecretInput::Ask { ask: true })
}

/// The one kind object a create/update carries.
pub fn change_kind(change: &ProfileChange) -> Option<ProfileItemKind> {
    KIND_KEYS.iter().copied().find(|&kind| change.has(kind))
}

/// Every change checked before anything is read or shown (batch validation before the card). Fails with `INVALID_ARGUMENT` /
/// `KIND_NOT_SUPPORTED` naming the change.
pub fn validate_changes(agent: Agent, changes: &[ProfileChange], caller: &ToolCaller) -> Result<()> {
    todo!()
}

// The daemon's agent-profile routes (through DaemonApi only)

/// What a profile error's message is followed by, by code.
fn error_hint(code: &str) -> Option<&'static str> {
    Some(match code {
        "ITEM_NOT_FOUND" => " get_agent_profile {agent} lists the items and their ids (a hook's id changes when it is edited).",
        "AGENT_NOT_INSTALLED" => " get_agent_profile {} shows which agents are installed.",
        "UNKNOWN_AGENT" => " get_agent_profile {} shows the agents.",
        "KIND_NOT_SUPPORTED" => " get_agent_profile {agent} → authoring.creatableKinds lists what the agent can create.",
        "IMPORT_NOT_FOUND" => " Scan again: edit_agent_profile {agent, changes: [{action: \"import_scan\", url}]}.",
        "ITEM_EXISTS" => " Pass onConflict \"replace\" or \"keep-both\" to create it anyway.",
        "CONFIG_UNREADABLE" => " The file must be fixed by hand first; get_agent_profile lists it under fileErrors.",
        "ITEM_LOCKED" => " Orquester or the agent CLI owns it.",
        "NOT_EDITABLE" | "NOT_TOGGLEABLE" | "NOT_DELETABLE" => {
            " Its source (get_agent_profile) says who manages it: a plugin, another agent, or the CLI."
        }
        _ => return None,
    })
}

/// A failed profile route as a [`ToolError`]: the daemon's `{error: {code, message}}` passes its code through unchanged, a hint
/// appended. No profile route quotes a secret value or a git URL.
pub fn profile_error(res: &DaemonResponse) -> ToolError {
    let mut error = daemon_error(res, None);
    if let Some(hint) = error_hint(&error.code) {
        if !error.message.ends_with(['.', '!', '?']) {
            error.message.push('.');
        }
        error.message.push_str(hint);
    }
    error
}

/// `{key: value, …}` as a request's query.
fn query<const N: usize>(entries: [(&str, String); N]) -> IndexMap<String, String> {
    entries.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}

/// `taken` as the reads take it: only when some name was claimed.
fn add_taken(query: &mut IndexMap<String, String>, taken: Option<&ProfileTakenNames>) {
    if let Some(taken) = taken.filter(|taken| taken.values().any(|names| !names.is_empty())) {
        query.insert("taken".to_owned(), json::stringify(taken));
    }
}

/// [`ProfileClient::import_detail`]'s pick order.
#[derive(Clone, Copy, Debug, Default)]
pub struct ImportDetailOrder<'a> {
    pub picks: Option<&'a [String]>,
    pub taken: Option<&'a ProfileTakenNames>,
}

/// The daemon's agent-profile routes; made by [`profile_client`]. A refused call fails with [`profile_error`]'s [`ToolError`].
#[derive(Clone, Copy)]
pub struct ProfileClient<'a> {
    api: &'a dyn DaemonApi,
}

/// A client over `api`.
pub fn profile_client(api: &dyn DaemonApi) -> ProfileClient<'_> {
    ProfileClient { api }
}

impl ProfileClient<'_> {
    async fn call<T: DeserializeOwned>(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<T> {
        let res = self.api.request(method, path, opts).await?;
        if res.status >= 400 {
            return Err(profile_error(&res).into());
        }
        json::from_value(res.body)
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.call(DaemonMethod::Get, path, DaemonRequestOptions::default()).await
    }

    async fn get_with<T: DeserializeOwned>(&self, path: &str, query: IndexMap<String, String>) -> Result<T> {
        self.call(DaemonMethod::Get, path, DaemonRequestOptions { query: Some(query), ..Default::default() }).await
    }

    async fn send<T: DeserializeOwned>(&self, method: DaemonMethod, path: &str, body: &impl Serialize) -> Result<T> {
        self.call(method, path, DaemonRequestOptions { body: Some(json::to_value(body)), ..Default::default() }).await
    }

    /// Every CLI's summary.
    pub async fn overview(&self) -> Result<AgentProfileOverviewResponse> {
        self.get(agent_profile_routes::OVERVIEW).await
    }

    /// One CLI's items, read now.
    pub async fn snapshot(&self, agent: Agent) -> Result<AgentProfileSnapshot> {
        self.get(&agent_profile_routes::snapshot(agent)).await
    }

    /// One item with its content.
    pub async fn item(&self, agent: Agent, id: &str) -> Result<ProfileItemDetail> {
        self.get(&agent_profile_routes::item(agent, id)).await
    }

    /// Create an item, or import picks of a scan.
    pub async fn create(&self, agent: Agent, body: &CreateProfileItemRequest) -> Result<ProfileMutationResponse> {
        self.send(DaemonMethod::Post, &agent_profile_routes::items(agent), body).await
    }

    /// Write an item's new definition over `revision`.
    pub async fn update(&self, agent: Agent, id: &str, revision: &str, draft: ProfileItemDraft) -> Result<ProfileMutationResponse> {
        let body = UpdateProfileItemRequest { revision: revision.to_owned(), draft };
        self.send(DaemonMethod::Put, &agent_profile_routes::item(agent, id), &body).await
    }

    /// Turn an item on or off.
    pub async fn set_enabled(&self, agent: Agent, id: &str, revision: &str, enabled: bool) -> Result<ProfileMutationResponse> {
        let body = SetProfileItemEnabledRequest { revision: revision.to_owned(), enabled };
        self.send(DaemonMethod::Post, &agent_profile_routes::item_enabled(agent, id), &body).await
    }

    /// Delete an item.
    pub async fn remove(&self, agent: Agent, id: &str, revision: &str) -> Result<ProfileMutationResponse> {
        let opts = DaemonRequestOptions { query: Some(query([("revision", revision.to_owned())])), ..Default::default() };
        self.call(DaemonMethod::Delete, &agent_profile_routes::item(agent, id), opts).await
    }

    /// Trust a Codex hook.
    pub async fn trust(&self, agent: Agent, id: &str, revision: &str) -> Result<ProfileMutationResponse> {
        let body = TrustProfileItemRequest { revision: revision.to_owned() };
        self.send(DaemonMethod::Post, &agent_profile_routes::item_trust(agent, id), &body).await
    }

    /// Copy an item to another CLI.
    pub async fn copy(&self, agent: Agent, id: &str, to_agent: Agent, on_conflict: ProfileConflictPolicy) -> Result<ProfileMutationResponse> {
        let body = CopyProfileItemRequest { to_agent, on_conflict: Some(on_conflict) };
        self.send(DaemonMethod::Post, &agent_profile_routes::item_copy(agent, id), &body).await
    }

    /// The global instruction file.
    pub async fn instructions(&self, agent: Agent) -> Result<ProfileInstructionsResponse> {
        self.get(&agent_profile_routes::instructions(agent)).await
    }

    /// Replace the global instruction file.
    pub async fn write_instructions(&self, agent: Agent, text: &str, revision: &str) -> Result<ProfileMutationResponse> {
        let body = WriteProfileInstructionsRequest { text: text.to_owned(), revision: revision.to_owned() };
        self.send(DaemonMethod::Put, &agent_profile_routes::instructions(agent), &body).await
    }

    /// Scan a Git repository for importable items.
    pub async fn import_git(&self, agent: Agent, url: &str) -> Result<ProfileImportScanResponse> {
        self.send(DaemonMethod::Post, &agent_profile_routes::import_git(agent), &ProfileImportGitRequest { url: url.to_owned() }).await
    }

    /// A marketplace's plugins.
    pub async fn marketplace_plugins(&self, agent: Agent, marketplace: &str) -> Result<MarketplacePluginsResponse> {
        self.get(&agent_profile_routes::marketplace_plugins(agent, marketplace)).await
    }

    /// An item's files in full.
    pub async fn item_files(&self, agent: Agent, id: &str) -> Result<ProfileItemFilesResponse> {
        self.get(&agent_profile_preview_routes::item_files(agent, id)).await
    }

    /// What a scan found, as `order` would import it. TS's defaults: `Fail`, no order.
    pub async fn import_detail(
        &self,
        agent: Agent,
        import_id: &str,
        on_conflict: ProfileConflictPolicy,
        order: ImportDetailOrder<'_>,
    ) -> Result<ProfileImportDetailResponse> {
        let mut query = query([("onConflict", on_conflict.to_string())]);
        if let Some(picks) = order.picks {
            query.insert("picks".to_owned(), json::stringify(picks));
        }
        add_taken(&mut query, order.taken);
        self.get_with(&agent_profile_preview_routes::import_detail(agent, import_id), query).await
    }

    /// The name a keep-both create lands on.
    pub async fn keep_both_name(
        &self,
        agent: Agent,
        kind: ProfileCopyableKind,
        name: &str,
        taken: Option<&ProfileTakenNames>,
    ) -> Result<ProfileKeepBothNameResponse> {
        let mut query = query([("kind", kind.to_string()), ("name", name.to_owned())]);
        add_taken(&mut query, taken);
        self.get_with(&agent_profile_preview_routes::keep_both_name(agent), query).await
    }

    /// An item as a copy would write it on `to_agent`.
    pub async fn copy_preview(
        &self,
        agent: Agent,
        id: &str,
        to_agent: Agent,
        on_conflict: ProfileConflictPolicy,
        taken: Option<&ProfileTakenNames>,
    ) -> Result<ProfileCopyPreviewResponse> {
        let mut query = query([("toAgent", to_agent.to_string()), ("onConflict", on_conflict.to_string())]);
        add_taken(&mut query, taken);
        self.get_with(&agent_profile_preview_routes::copy_preview(agent, id), query).await
    }

    /// A marketplace plugin's contents.
    pub async fn plugin_preview(&self, agent: Agent, marketplace: &str, plugin: &str) -> Result<ProfilePluginPreviewResponse> {
        self.get(&agent_profile_preview_routes::plugin_preview(agent, marketplace, plugin)).await
    }

    /// Whether an MCP definition would reach this daemon's `/mcp`.
    pub async fn daemon_pointing(&self, body: &DaemonMcpCheckRequest) -> Result<DaemonMcpCheckResponse> {
        self.send(DaemonMethod::Post, DAEMON_MCP_SERVERS_CHECK_ROUTE, body).await
    }
}

// Helpers

/// A URL as a card or result shows it: credentials written into it replaced by `***`.
pub fn redact_url_credentials(url: &str) -> String {
    todo!()
}

/// The digest a `files` pin compares (paths, hashes, flags).
pub fn tree_digest(tree: &ProfilePreviewTree) -> String {
    todo!()
}

/// A unified diff of two texts (3 lines of context). Falls back to whole-text replace for huge inputs.
pub fn unified_diff(before: &str, after: &str, old_name: &str, new_name: &str) -> String {
    todo!()
}

/// The file text an agent's markdown item is written as (OpenCode's YAML 1.1 reader gets YAML 1.1).
pub fn document_text(agent: Agent, frontmatter: &Map<String, Value>, body: &str) -> Result<String> {
    todo!()
}

// Facts: what a change's card shows and pins (read through DaemonApi)

/// A plugin's MCP server that points at this daemon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginPointing {
    pub name: String,
    pub reason: DaemonPointingReason,
}

/// What was read for one change.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChangeFacts {
    /// The item the change targets, as the snapshot lists it now.
    pub item: Option<ProfileItem>,
    pub detail: Option<ProfileItemDetail>,
    pub files: Option<ProfileItemFilesResponse>,
    pub instructions: Option<ProfileInstructionsResponse>,
    pub import_detail: Option<ProfileImportDetailResponse>,
    pub plugin: Option<ProfilePluginPreviewResponse>,
    /// create with onConflict "replace": the item it would replace.
    pub replaces: Option<ProfileItem>,
    /// create (mcp, skill, command): the name it is written under: the adapter's own keep-both naming, or the name itself.
    pub written_name: Option<String>,
    /// copy: the item as the target will get it (converted, named).
    pub copy: Option<ProfileCopyPreviewResponse>,
    pub pointing: Option<DaemonPointingReason>,
    /// A plugin's MCP servers that point at this daemon (install, or enabling an installed one).
    pub plugin_pointing: Option<Vec<PluginPointing>>,
}

/// A batch with what was read for each change (`facts[i]` is `changes[i]`'s) and the pins over it.
#[derive(Clone, Debug, PartialEq)]
pub struct BatchFacts {
    pub agent: Agent,
    pub changes: Vec<ProfileChange>,
    pub facts: Vec<ChangeFacts>,
    pub pins: IndexMap<String, String>,
}

/// Everything the batch's card shows, read now, and the pins over it. Fails with `PROFILE_CONFLICT` when the agent named a revision
/// that is no longer current (before any card), and with the codes a read answers (ITEM_NOT_FOUND, IMPORT_NOT_FOUND, …).
pub async fn read_batch_facts(api: &dyn DaemonApi, agent: Agent, changes: &[ProfileChange]) -> Result<BatchFacts> {
    todo!()
}

/// Re-read what the card pinned and refuse `PREVIEW_STALE` on any difference, immediately before the first write (nothing has been
/// written yet).
pub async fn verify_pins(api: &dyn DaemonApi, agent: Agent, changes: &[ProfileChange], pins: &IndexMap<String, String>) -> Result<()> {
    todo!()
}

// The card

/// The change in words: "add the skill `x`", "delete the hook `Stop`", …
pub fn change_phrase(agent: Agent, change: &ProfileChange, fact: Option<&ChangeFacts>) -> String {
    todo!()
}

/// The card for the whole batch, from facts read now. Fails with `PREVIEW_TOO_LARGE`.
pub fn build_preview(batch: &BatchFacts, caller: &ToolCaller) -> Result<ApprovalPreview> {
    todo!()
}

/// The card preview for `edit_agent_profile` (validation, reads, card).
pub async fn edit_preview(agent: Agent, changes: &[ProfileChange], ctx: &ScopeContext) -> Result<ApprovalPreview> {
    validate_changes(agent, changes, &ctx.caller)?;
    build_preview(&read_batch_facts(&*ctx.api, agent, changes).await?, &ctx.caller)
}
