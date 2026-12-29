//! Port of apps/daemon/src/mcp/tools/agent-profile-preview.ts
//!
//! `edit_agent_profile`'s batch: the change model, its validation (before any card), the daemon reads a card needs, the card itself
//! and the pins that make what was approved what runs.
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
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_infra_1::agent_profile::infra::frontmatter::{
    Frontmatter, FrontmatterYamlOptions, frontmatter_from_json, frontmatter_to_json, merge_frontmatter, serialize_markdown_document,
};
use orq_api_5::api_pkg::{
    AGENT_PROFILE_CREATABLE_KINDS, AgentProfileAgentId, AgentProfileOverviewResponse, AgentProfileRecord, AgentProfileSnapshot, ApprovalPreviewChange,
    ApprovalPreviewChangeKind, ApprovalPreviewFieldRow, ApprovalPreviewFieldState, ApprovalPreviewFileFlag, ApprovalPreviewSection,
    CopyProfileItemRequest, CreateProfileItemRequest,
    DAEMON_MCP_SERVERS_CHECK_ROUTE, DaemonMcpCheckRequest, DaemonMcpCheckResponse, DaemonMcpReplaced, DaemonPointingReason, MarketplacePluginsResponse,
    MarketplaceSource, McpTransport, PROFILE_ITEM_KIND_LABELS, ProfileConflictPolicy, ProfileCopyPreviewResponse, ProfileCopyableKind, ProfileDocumentKind,
    ProfileImportDetailResponse, ProfileImportGitRequest, ProfileImportScanResponse, ProfileImportSource, ProfileInstructionsResponse, ProfileItem, ProfileItemDetail,
    ProfileItemDraft, ProfileItemFilesResponse, ProfileItemKind, ProfileKeepBothNameResponse, ProfileMutationResponse, ProfilePluginPreviewResponse,
    ProfilePluginPreviewSource, ProfilePluginProvides, ProfilePreviewFile, ProfilePreviewFileFlag, ProfilePreviewTree, ProfileTakenNames, SecretEntryView, SetProfileItemEnabledRequest, ToolApprovalSecretField, TrustProfileItemRequest, UpdateProfileItemRequest,
    WriteProfileInstructionsRequest, agent_profile_preview_routes, agent_profile_routes, mcp_env_refs,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error, invalid};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text, quoted};
use orq_mcp_catalog_1::mcp::catalog::approval_card::{caution, code, danger, diff, fields, row, text, titled_text, untitled_fields};
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalPreview, ScopeContext, ToolCaller, agent_label};
use rt::{Result, json, str16};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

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

rt::string_enum! {
    /// A change's fields besides `action` and the kind objects, in the order they are looked for.
    enum OtherKey {
        Id = "id",
        Revision = "revision",
        ToAgent = "toAgent",
        OnConflict = "onConflict",
        Text = "text",
        Url = "url",
        ImportId = "importId",
        Picks = "picks",
    }
}

impl OtherKey {
    /// `change[key] !== undefined`.
    const fn is_in(self, change: &ProfileChange) -> bool {
        match self {
            Self::Id => change.id.is_some(),
            Self::Revision => change.revision.is_some(),
            Self::ToAgent => change.to_agent.is_some(),
            Self::OnConflict => change.on_conflict.is_some(),
            Self::Text => change.text.is_some(),
            Self::Url => change.url.is_some(),
            Self::ImportId => change.import_id.is_some(),
            Self::Picks => change.picks.is_some(),
        }
    }
}

/// The fields an action takes (beyond `action`); `kinds`: one kind object, from these.
struct ActionFields {
    required: &'static [OtherKey],
    optional: &'static [OtherKey],
    kinds: Option<&'static [ProfileItemKind]>,
}

const fn action_fields(action: ProfileAction) -> ActionFields {
    use OtherKey::{Id, ImportId, OnConflict, Picks, Revision, Text, ToAgent, Url};
    use ProfileItemKind::{Command, Hook, Mcp, Skill};
    let (required, optional, kinds): (&'static [OtherKey], &'static [OtherKey], Option<&'static [ProfileItemKind]>) = match action {
        ProfileAction::Create => (&[], &[OnConflict], Some(KIND_KEYS)),
        ProfileAction::Update => (&[Id], &[Revision], Some(&[Mcp, Skill, Command, Hook])),
        ProfileAction::Enable | ProfileAction::Disable | ProfileAction::Delete | ProfileAction::TrustHook => (&[Id], &[Revision], None),
        ProfileAction::Copy => (&[Id, ToAgent], &[OnConflict], None),
        ProfileAction::WriteInstructions => (&[Text], &[Revision], None),
        ProfileAction::ImportScan => (&[Url], &[], None),
        ProfileAction::ImportPick => (&[ImportId, Picks], &[OnConflict], None),
    };
    ActionFields { required, optional, kinds }
}

/// Whether a value is left to the user (`{ask: true}`).
pub const fn is_ask(value: &SecretInput) -> bool {
    matches!(value, SecretInput::Ask { ask: true })
}

/// The one kind object a create/update carries.
pub fn change_kind(change: &ProfileChange) -> Option<ProfileItemKind> {
    KIND_KEYS.iter().copied().find(|&kind| change.has(kind))
}

/// `a, b, c`.
fn listed<T: ToString>(names: &[T]) -> String {
    names.iter().map(T::to_string).collect::<Vec<_>>().join(", ")
}

const fn is_or_are(count: usize) -> &'static str {
    if count == 1 { "is" } else { "are" }
}

fn at_change(index: usize) -> String {
    format!("changes[{index}]")
}

/// Every change checked before anything is read or shown (batch validation before the card). Fails with `INVALID_ARGUMENT` /
/// `KIND_NOT_SUPPORTED` naming the change.
pub fn validate_changes(agent: Agent, changes: &[ProfileChange], caller: &ToolCaller) -> Result<()> {
    let mut ids: HashSet<&str> = HashSet::new();
    let mut instructions = 0;
    for (index, change) in changes.iter().enumerate() {
        let action = change.action;
        let spec = action_fields(action);
        let at = format!("{} ({action})", at_change(index));
        if let Some(key) = spec.required.iter().find(|key| !key.is_in(change)) {
            return Err(invalid(format!("{at}: {key} is required.")));
        }
        let extra: Vec<OtherKey> = OtherKey::ALL.iter().copied().filter(|key| key.is_in(change) && !spec.required.contains(key) && !spec.optional.contains(key)).collect();
        if !extra.is_empty() {
            return Err(invalid(format!("{at}: {} {} not used by {action}.", listed(&extra), is_or_are(extra.len()))));
        }
        let kinds: Vec<ProfileItemKind> = KIND_KEYS.iter().copied().filter(|&kind| change.has(kind)).collect();
        if let Some(allowed) = spec.kinds {
            if kinds.len() != 1 || !allowed.contains(&kinds[0]) {
                let got = if kinds.len() > 1 { format!(" (got {})", listed(&kinds)) } else { String::new() };
                return Err(invalid(format!("{at}: pass exactly one of {}{got}.", listed(allowed))));
            }
        } else if !kinds.is_empty() {
            return Err(invalid(format!("{at}: {} {} not used by {action}.", listed(&kinds), is_or_are(kinds.len()))));
        }
        let kind = kinds.first().copied();
        if let (ProfileAction::Create, Some(kind)) = (action, kind) {
            let creatable = AGENT_PROFILE_CREATABLE_KINDS[agent];
            if !creatable.contains(&kind) {
                return Err(ToolError::new(
                    "KIND_NOT_SUPPORTED",
                    format!(
                        "{at}: {} cannot create {} here; it can create: {}.",
                        CLI_LABELS[agent],
                        PROFILE_ITEM_KIND_LABELS[kind].many.to_lowercase(),
                        listed(creatable)
                    ),
                )
                .into());
            }
            validate_create(change, kind, &at)?;
        }
        if let (ProfileAction::Update, Some(mcp)) = (action, &change.mcp) {
            validate_mcp_transport(mcp, mcp.transport, &at, false)?;
        }
        if action == ProfileAction::Copy && change.to_agent == Some(agent) {
            return Err(invalid(format!("{at}: toAgent must be another agent.")));
        }
        if action == ProfileAction::WriteInstructions {
            instructions += 1;
            if instructions > 1 {
                return Err(invalid(format!("{at}: one write_instructions per call.")));
            }
        }
        if let Some(id) = &change.id
            && !ids.insert(id)
        {
            return Err(invalid(format!("{at}: \"{}\" is changed twice in one call; merge the changes.", clip_text(id, MAX_ECHO_CHARS))));
        }
        let Some(mcp) = &change.mcp else { continue };
        for (field, map) in [("env", &mcp.env), ("headers", &mcp.headers)] {
            for (key, value) in map.iter().flatten() {
                if *value == SecretInput::Remove && action == ProfileAction::Create {
                    return Err(invalid(format!("{at}: mcp.{field}.{key}: null removes a value and only applies to update.")));
                }
                if is_ask(value) && caller.thread().is_none() {
                    return Err(invalid(format!(
                        "{at}: mcp.{field}.{key}: {{ask: true}} asks the user in an approval card, which external callers do not get; pass the value."
                    )));
                }
            }
        }
    }
    Ok(())
}

fn validate_create(change: &ProfileChange, kind: ProfileItemKind, at: &str) -> Result<()> {
    let named = |doc: &Option<DocumentChange>| doc.as_ref().is_some_and(|doc| json::non_empty(doc.name.as_deref()).is_some());
    match kind {
        ProfileItemKind::Mcp => {
            let Some(mcp) = change.mcp.as_ref().filter(|mcp| json::non_empty(mcp.name.as_deref()).is_some()) else {
                return Err(invalid(format!("{at}: mcp.name is required.")));
            };
            let transport = mcp.transport.unwrap_or(if mcp.url.is_some() { McpTransport::Http } else { McpTransport::Stdio });
            validate_mcp_transport(mcp, Some(transport), at, true)
        }
        ProfileItemKind::Skill if !named(&change.skill) => Err(invalid(format!("{at}: {kind}.name is required."))),
        ProfileItemKind::Command if !named(&change.command) => Err(invalid(format!("{at}: {kind}.name is required."))),
        ProfileItemKind::Hook => match &change.hook {
            Some(HookChange { event: Some(event), command: Some(command), .. }) if !event.is_empty() && !command.is_empty() => Ok(()),
            _ => Err(invalid(format!("{at}: hook.event and hook.command are required."))),
        },
        ProfileItemKind::Plugin => match &change.plugin {
            Some(PluginChange { plugin: Some(_), marketplace: Some(_), spec: None } | PluginChange { plugin: None, marketplace: None, spec: Some(_) }) => Ok(()),
            _ => Err(invalid(format!("{at}: plugin is {{plugin, marketplace}} or, for OpenCode, {{spec}}."))),
        },
        ProfileItemKind::Skill | ProfileItemKind::Command | ProfileItemKind::Marketplace => Ok(()),
    }
}

/// The refusal for fields of `mcp` a server of this transport does not take.
fn wrong_transport_fields(mcp: &McpChange, transport: McpTransport) -> Option<String> {
    let stdio = transport == McpTransport::Stdio;
    let not_for: &[(&str, bool)] = if stdio {
        &[("url", mcp.url.is_some()), ("headers", mcp.headers.is_some())]
    } else {
        &[("command", mcp.command.is_some()), ("args", mcp.args.is_some()), ("cwd", matches!(mcp.cwd, Some(Some(_)))), ("env", mcp.env.is_some())]
    };
    let wrong: Vec<&str> = not_for.iter().filter(|(_, given)| *given).map(|(key, _)| *key).collect();
    if wrong.is_empty() {
        return None;
    }
    let a = if stdio { " stdio".to_owned() } else { format!("n {transport}") };
    Some(format!(
        "mcp {} {} not for a{a} server (stdio takes command, args, cwd, env; http and sse take url, headers).",
        listed(&wrong),
        is_or_are(wrong.len())
    ))
}

/// The refusal for an update that cannot apply to the server's current transport: fields it would drop, or a switch between stdio and
/// remote without the command or url the server then needs.
pub fn update_transport_refusal(patch: &McpChange, current: McpTransport) -> Option<String> {
    let Some(transport) = patch.transport else {
        return wrong_transport_fields(patch, current).map(|wrong| format!("{wrong} Pass mcp.transport to switch the server."));
    };
    if same_transport_side(transport, current) {
        return None;
    }
    if transport == McpTransport::Stdio {
        return patch.command.is_none().then(|| "mcp.command is required when switching the server to stdio.".to_owned());
    }
    patch.url.is_none().then(|| format!("mcp.url is required when switching the server to {transport}."))
}

/// Whether both are stdio or both remote. A server moved to the other side keeps none of its URL, headers, env and command line.
pub fn same_transport_side(a: McpTransport, b: McpTransport) -> bool {
    (a == McpTransport::Stdio) == (b == McpTransport::Stdio)
}

fn validate_mcp_transport(mcp: &McpChange, transport: Option<McpTransport>, at: &str, create: bool) -> Result<()> {
    let Some(transport) = transport else { return Ok(()) };
    if let Some(wrong) = wrong_transport_fields(mcp, transport) {
        return Err(invalid(format!("{at}: {wrong}")));
    }
    let stdio = transport == McpTransport::Stdio;
    if create && stdio && mcp.command.is_none() {
        return Err(invalid(format!("{at}: mcp.command is required for a stdio server (or pass url for an http one).")));
    }
    if create && !stdio && mcp.url.is_none() {
        return Err(invalid(format!("{at}: mcp.url is required for an {transport} server.")));
    }
    Ok(())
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
fn add_taken(query: &mut IndexMap<String, String>, taken: &ProfileTakenNames) {
    if taken.values().any(|names| !names.is_empty()) {
        query.insert("taken".to_owned(), json::stringify(taken));
    }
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

    /// What a scan found, as `picks` in that order would import it.
    pub async fn import_detail(
        &self,
        agent: Agent,
        import_id: &str,
        on_conflict: ProfileConflictPolicy,
        picks: &[String],
        taken: &ProfileTakenNames,
    ) -> Result<ProfileImportDetailResponse> {
        let mut query = query([("onConflict", on_conflict.to_string()), ("picks", json::stringify(picks))]);
        add_taken(&mut query, taken);
        self.get_with(&agent_profile_preview_routes::import_detail(agent, import_id), query).await
    }

    /// The name a keep-both create lands on.
    pub async fn keep_both_name(
        &self,
        agent: Agent,
        kind: ProfileCopyableKind,
        name: &str,
        taken: &ProfileTakenNames,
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
        taken: &ProfileTakenNames,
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
    rt::re!(r"^([a-z][a-z0-9+.-]*:\/\/)[^/?#\s]+@", "i").replace(url, "$1***@")
}

/// The digest a `files` pin compares (paths, hashes, flags).
pub fn tree_digest(tree: &ProfilePreviewTree) -> String {
    let mut hash = rt::crypto::sha256();
    for file in &tree.files {
        let flag = file.flag.map(|flag| flag.to_string()).unwrap_or_default();
        hash.push(format!("{}\0{}\0{flag}\n", file.path, file.sha256));
    }
    hash.push(if tree.complete { "complete" } else { "partial" });
    hash.digest_hex()
}

/// Bits per character of `text`.
fn entropy(text: &str) -> f64 {
    let mut counts: IndexMap<char, usize> = IndexMap::new();
    for char in text.chars() {
        *counts.entry(char).or_default() += 1;
    }
    let length = str16::len(text) as f64;
    counts.values().fold(0.0, |bits, &count| {
        let p = count as f64 / length;
        bits - p * p.log2()
    })
}

/// Whether a plain env / header value the AGENT wrote looks like a secret (flagged on the card).
fn looks_like_secret(key: &str, value: &str) -> bool {
    let env_reference = rt::re!(r"^\s*(?:\$\{?[A-Za-z_][A-Za-z0-9_]*\}?|\{env:[A-Za-z_][A-Za-z0-9_]*\}|\$\{env:[A-Za-z_][A-Za-z0-9_]*\})\s*$");
    if str16::trim(value).is_empty() || env_reference.test(value) {
        return false;
    }
    let secret_key =
        rt::re!(r"(token|secret|passw|pwd|api[_-]?key|apikey|auth|bearer|credential|cookie|session|private[_-]?key|access[_-]?key|signature)", "i");
    if secret_key.test(key) {
        return true;
    }
    let unprefixed = rt::re!(r"^\s*bearer\s+", "i").replace(value, "");
    let bare = str16::trim(&unprefixed);
    let secret_prefix =
        rt::re!(r"^(sk-|sk_|pk_live|rk_live|ghp_|gho_|ghu_|ghs_|ghr_|github_pat_|glpat-|xox[abpres]-|AKIA|ASIA|AIza|eyJ[A-Za-z0-9_-]{10,}\.)");
    if rt::re!(r"^\s*bearer\s+\S{8,}", "i").test(value) || secret_prefix.test(bare) {
        return true;
    }
    // A path or an option (`/usr/lib/x.so`, `--require=…`) is not a token, however varied its letters.
    if rt::re!(r"^[-./~]").test(bare) || rt::re!(r"\/[^/]+\.[A-Za-z0-9]+$").test(bare) {
        return false;
    }
    str16::len(bare) >= 24 && rt::re!(r"^[A-Za-z0-9+/=_.~-]+$").test(bare) && entropy(bare) >= 3.5
}

/// A unified diff's row: kept, only before, or only after.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DiffTag {
    Same,
    Old,
    New,
}

/// The rows that turn `a` into `b`: the longest common subsequence kept. Whole-text replace for huge inputs.
fn diff_ops<'t>(a: &[&'t str], b: &[&'t str]) -> Vec<(DiffTag, &'t str)> {
    let (n, m) = (a.len(), b.len());
    if n * m > 4_000_000 {
        return a.iter().map(|line| (DiffTag::Old, *line)).chain(b.iter().map(|line| (DiffTag::New, *line))).collect();
    }
    // LCS table (lengths of the suffixes), then one walk.
    let width = m + 1;
    let mut table = vec![0_u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * width + j] =
                if a[i] == b[j] { table[(i + 1) * width + j + 1] + 1 } else { table[(i + 1) * width + j].max(table[i * width + j + 1]) };
        }
    }
    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push((DiffTag::Same, a[i]));
            i += 1;
            j += 1;
        } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            ops.push((DiffTag::Old, a[i]));
            i += 1;
        } else {
            ops.push((DiffTag::New, b[j]));
            j += 1;
        }
    }
    ops.extend(a[i..].iter().map(|line| (DiffTag::Old, *line)));
    ops.extend(b[j..].iter().map(|line| (DiffTag::New, *line)));
    ops
}

/// A unified diff of two texts (3 lines of context). Falls back to whole-text replace for huge inputs.
pub fn unified_diff(before: &str, after: &str, old_name: &str, new_name: &str) -> String {
    const CONTEXT: usize = 3;
    fn lines(text: &str) -> Vec<&str> {
        if text.is_empty() { Vec::new() } else { text.strip_suffix('\n').unwrap_or(text).split('\n').collect() }
    }
    let ops = diff_ops(&lines(before), &lines(after));
    let mut out = vec![format!("--- {old_name}"), format!("+++ {new_name}")];
    // The (old, new) line each op is at.
    let mut counters = Vec::with_capacity(ops.len());
    let (mut old_line, mut new_line) = (1, 1);
    for (tag, _) in &ops {
        counters.push((old_line, new_line));
        old_line += usize::from(*tag != DiffTag::New);
        new_line += usize::from(*tag != DiffTag::Old);
    }
    let mut index = 0;
    while let Some(change) = ops[index..].iter().position(|(tag, _)| *tag != DiffTag::Same) {
        index += change;
        let start = index.saturating_sub(CONTEXT);
        let (mut end, mut last_change) = (index, index);
        while end < ops.len() && (ops[end].0 != DiffTag::Same || end - last_change <= CONTEXT * 2) {
            if ops[end].0 != DiffTag::Same {
                last_change = end;
            }
            end += 1;
        }
        let end = ops.len().min(last_change + CONTEXT + 1);
        let hunk = &ops[start..end];
        let count = |absent: DiffTag| hunk.iter().filter(|(tag, _)| *tag != absent).count();
        let (old_count, new_count) = (count(DiffTag::New), count(DiffTag::Old));
        let (old_at, new_at) = counters[start];
        let (old_start, new_start) = (old_at - usize::from(old_count == 0), new_at - usize::from(new_count == 0));
        out.push(format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@"));
        for (tag, line) in hunk {
            let mark = match tag {
                DiffTag::Same => ' ',
                DiffTag::Old => '-',
                DiffTag::New => '+',
            };
            out.push(format!("{mark}{line}"));
        }
        index = end;
    }
    if out.len() == 2 {
        out.push("(no change)".to_owned());
    }
    out.join("\n")
}

/// The file text an agent's markdown item is written as (OpenCode's YAML 1.1 reader gets YAML 1.1).
pub fn document_text(agent: Agent, frontmatter: &Map<String, Value>, body: &str) -> Result<String> {
    let options = if agent == Agent::Opencode { FrontmatterYamlOptions::V1_1 } else { FrontmatterYamlOptions::default() };
    serialize_markdown_document(&as_frontmatter(frontmatter), body, options)
}

/// A JSON object as a frontmatter, its keys in JavaScript's order.
fn as_frontmatter(object: &Map<String, Value>) -> Frontmatter {
    let mut object = object.clone();
    json::order_keys(&mut object);
    frontmatter_from_json(&object)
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

/// What a read did not give though the change's action needs it (TS dereferences it).
fn need<'v, T: ?Sized>(value: Option<&'v T>, what: &str) -> Result<&'v T> {
    value.ok_or_else(|| rt::Error::type_error(format!("{what} is undefined")))
}

/// The snapshot item a change names; ITEM_NOT_FOUND when it does not exist.
fn find_item<'s>(snapshot: &'s AgentProfileSnapshot, agent: Agent, id: &str, index: usize) -> Result<&'s ProfileItem> {
    const CODE: &str = "ITEM_NOT_FOUND";
    snapshot.items.iter().find(|entry| entry.id == id).ok_or_else(|| {
        let hint = error_hint(CODE).unwrap_or_default();
        ToolError::new(CODE, format!("{}: {} has no item \"{}\".{hint}", at_change(index), CLI_LABELS[agent], clip_text(id, MAX_ECHO_CHARS))).into()
    })
}

/// One definition of an MCP server, as a daemon-pointing check takes it.
struct ServerDefinition {
    url: Option<String>,
    values: Vec<String>,
    env_refs: Option<Vec<String>>,
}

/// Every definition of one MCP server a plugin's own JSON files carry (its URL, command line, header and env values, the environment
/// variables it names): one per file, so several installed versions defining the same name are each checked: what the CLI loads may be any of them.
fn plugin_server_definitions(files: &[ProfilePreviewFile], name: &str) -> Vec<ServerDefinition> {
    fn strings(value: Option<&Value>) -> Vec<String> {
        let text = |value: &Value| value.as_str().map(str::to_owned);
        match value {
            Some(Value::String(value)) => vec![value.clone()],
            Some(Value::Array(values)) => values.iter().filter_map(text).collect(),
            Some(Value::Object(values)) => values.values().filter_map(text).collect(),
            _ => Vec::new(),
        }
    }
    let mut out = Vec::new();
    for file in files {
        let Some(text) = file.text.as_deref().filter(|_| file.path.ends_with(".json")) else { continue };
        let Ok(doc) = json::parse(text) else { continue };
        let servers = doc.get("mcpServers").filter(|servers| servers.is_object() || servers.is_array()).unwrap_or(&doc);
        // A list names its servers by position, as `Object.entries` does.
        let server = match servers {
            Value::Array(list) => list.iter().enumerate().find_map(|(at, server)| (at.to_string() == name).then_some(server)),
            servers => servers.get(name),
        };
        let Some(Value::Object(server)) = server else { continue };
        out.push(ServerDefinition {
            url: server.get("url").and_then(Value::as_str).map(str::to_owned),
            values: ["headers", "http_headers", "env", "args", "command"].into_iter().flat_map(|key| strings(server.get(key))).collect(),
            env_refs: Some(mcp_env_refs(server)).filter(|names| !names.is_empty()),
        });
    }
    out
}

/// A plugin's MCP servers that point at this daemon: every definition of each (URL, bearer where its files carry one, command line) and
/// the name; flagged when ANY definition points.
async fn plugin_pointing(client: &ProfileClient<'_>, agent: Agent, provides: &ProfilePluginProvides, files: &[ProfilePreviewFile]) -> Result<Vec<PluginPointing>> {
    let mut out = Vec::new();
    let names: IndexSet<&str> = provides.mcp_servers.iter().map(|server| server.name.as_str()).collect();
    for name in names {
        let mut definitions = plugin_server_definitions(files, name);
        // As `provides` lists them (a definition the files scan could not attribute, an inline one).
        definitions.extend(provides.mcp_servers.iter().filter(|server| server.name == name).map(|server| ServerDefinition {
            url: server.url.clone(),
            values: server.command.iter().filter(|command| !command.is_empty()).chain(server.args.iter().flatten()).cloned().collect(),
            env_refs: None,
        }));
        for definition in definitions {
            let ServerDefinition { url, values, env_refs } = definition;
            let checked = client.daemon_pointing(&DaemonMcpCheckRequest { agent, name: name.to_owned(), url, values: Some(values), env_refs, ..Default::default() }).await?;
            if let Some(reason) = checked.reason {
                out.push(PluginPointing { name: name.to_owned(), reason });
                break;
            }
        }
    }
    Ok(out)
}

/// The MCP definition values a daemon-pointing check sends (plain values only; asked ones are unknown yet).
fn plain_values(mcp: &McpChange) -> Vec<String> {
    let maps = [&mcp.env, &mcp.headers].into_iter().flatten().flat_map(IndexMap::values);
    maps.filter_map(SecretInput::as_value)
        .chain(mcp.args.iter().flatten().map(String::as_str))
        .chain(json::non_empty(mcp.command.as_deref()))
        .map(str::to_owned)
        .collect()
}

/// The environment variables an MCP change names, for a daemon-pointing check.
fn written_env_refs(mcp: &McpChange) -> Option<Vec<String>> {
    mcp.advanced.as_ref().map(mcp_env_refs).filter(|names| !names.is_empty())
}

/// What an update replaces of an MCP server: its current values there are not checked again.
fn replaced_parts(mcp: &McpChange) -> Option<DaemonMcpReplaced> {
    let keys = |map: &Option<IndexMap<String, SecretInput>>| map.iter().flat_map(IndexMap::keys).cloned().collect();
    let replaced = DaemonMcpReplaced {
        env: keys(&mcp.env),
        headers: keys(&mcp.headers),
        advanced: mcp.advanced.iter().flat_map(Map::keys).cloned().collect(),
        args: mcp.args.is_some(),
        command: json::non_empty(mcp.command.as_deref()).is_some(),
    };
    (replaced != DaemonMcpReplaced::default()).then_some(replaced)
}

/// The names some changes of a batch write or free, per target agent and kind.
#[derive(Default)]
struct BatchNames(HashMap<Agent, ProfileTakenNames>);

impl BatchNames {
    /// One agent's names: every kind has a list.
    fn of(&mut self, target: Agent) -> &mut ProfileTakenNames {
        self.0.entry(target).or_insert_with(|| {
            [ProfileCopyableKind::Mcp, ProfileCopyableKind::Skill, ProfileCopyableKind::Command].into_iter().map(|kind| (kind, Vec::new())).collect()
        })
    }

    fn list(&mut self, target: Agent, kind: ProfileCopyableKind) -> &mut Vec<String> {
        self.of(target).entry(kind).or_default()
    }

    fn has(&mut self, target: Agent, kind: ProfileCopyableKind, name: &str) -> bool {
        self.list(target, kind).iter().any(|known| known == name)
    }

    /// `change` writes `name`.
    fn claim(&mut self, index: usize, target: Agent, kind: ProfileCopyableKind, name: &str) -> Result<()> {
        if self.has(target, kind, name) {
            // Only keep-both steps aside; "fail" would stop the batch half-way, "replace" overwrite an earlier change.
            return Err(invalid(format!(
                "{}: the {} \"{}\" is also written by an earlier change of this call in {}. Use onConflict \"keep-both\", or drop one of them.",
                at_change(index),
                kind_one(kind.into()),
                clip_text(name, MAX_ECHO_CHARS),
                CLI_LABELS[target]
            )));
        }
        self.list(target, kind).push(name.to_owned());
        Ok(())
    }

    /// Refuses a change landing on a name an earlier one deletes or renames.
    fn refuse_moved(&mut self, index: usize, target: Agent, kind: ProfileCopyableKind, names: &[&str]) -> Result<()> {
        match names.iter().find(|name| self.has(target, kind, name)) {
            Some(hit) => Err(invalid(format!(
                "{}: the {} name \"{}\" is deleted or renamed by an earlier change of this call in {}. Make that change in its own call first.",
                at_change(index),
                kind_one(kind.into()),
                clip_text(hit, MAX_ECHO_CHARS),
                CLI_LABELS[target]
            ))),
            None => Ok(()),
        }
    }
}

/// The kinds that can be copied, and so named by keep-both.
const fn copyable(kind: ProfileItemKind) -> Option<ProfileCopyableKind> {
    match kind {
        ProfileItemKind::Mcp => Some(ProfileCopyableKind::Mcp),
        ProfileItemKind::Skill => Some(ProfileCopyableKind::Skill),
        ProfileItemKind::Command => Some(ProfileCopyableKind::Command),
        ProfileItemKind::Hook | ProfileItemKind::Plugin | ProfileItemKind::Marketplace => None,
    }
}

const fn copyable_document(kind: ProfileDocumentKind) -> ProfileCopyableKind {
    match kind {
        ProfileDocumentKind::Skill => ProfileCopyableKind::Skill,
        ProfileDocumentKind::Command => ProfileCopyableKind::Command,
    }
}

/// `change[kind].name`.
fn change_name(change: &ProfileChange, kind: ProfileItemKind) -> Option<&str> {
    match kind {
        ProfileItemKind::Mcp => change.mcp.as_ref()?.name.as_deref(),
        ProfileItemKind::Skill => change.skill.as_ref()?.name.as_deref(),
        ProfileItemKind::Command => change.command.as_ref()?.name.as_deref(),
        ProfileItemKind::Marketplace => change.marketplace.as_ref()?.name.as_deref(),
        ProfileItemKind::Hook | ProfileItemKind::Plugin => None,
    }
}

/// A batch's reads: the agent's snapshot is read once, when a change first needs it.
struct BatchReader<'a> {
    client: ProfileClient<'a>,
    agent: Agent,
    snapshot: Option<AgentProfileSnapshot>,
    /// The names earlier changes of this batch write, per target agent and kind: the writes run in order, so a later keep-both finds
    /// them taken (and gets the next suffix), exactly as on disk.
    claimed: BatchNames,
    /// Names an earlier change deletes or renames (from and to). The agents' naming reads the disk, which cannot know a name will be
    /// freed or taken half-way through the batch: a later change landing on one of them is refused before the card rather than shown
    /// under a name it would not get (refuse, not predict).
    moved: BatchNames,
    pins: IndexMap<String, String>,
}

impl BatchReader<'_> {
    async fn snapshot(&mut self) -> Result<&AgentProfileSnapshot> {
        let snapshot = match self.snapshot.take() {
            Some(snapshot) => snapshot,
            None => self.client.snapshot(self.agent).await?,
        };
        Ok(self.snapshot.insert(snapshot))
    }

    fn pin(&mut self, index: usize, what: &str, value: impl Into<String>) {
        self.pins.insert(format!("c{index}.{what}"), value.into());
    }

    async fn read_create(&mut self, index: usize, change: &ProfileChange, fact: &mut ChangeFacts) -> Result<()> {
        let (client, agent) = (self.client, self.agent);
        let kind = change_kind(change).ok_or_else(|| rt::Error::type_error("the kind is undefined"))?;
        if let (ProfileItemKind::Mcp, Some(mcp)) = (kind, &change.mcp) {
            let url = mcp.url.clone().filter(|url| !url.is_empty());
            let name = mcp.name.clone().unwrap_or_default();
            fact.pointing = client.daemon_pointing(&DaemonMcpCheckRequest { agent, name, url, values: Some(plain_values(mcp)), env_refs: written_env_refs(mcp), ..Default::default() }).await?.reason;
        }
        if let (ProfileItemKind::Plugin, Some(PluginChange { plugin: Some(plugin), marketplace, .. })) = (kind, &change.plugin) {
            let preview = client.plugin_preview(agent, marketplace.as_deref().unwrap_or_default(), plugin).await?;
            let files = if let ProfilePluginPreviewSource::Local(tree) = &preview.source {
                self.pin(index, "files", tree_digest(tree));
                tree.files.as_slice()
            } else {
                &[]
            };
            self.pin(index, "commit", preview.commit.as_deref().unwrap_or("none"));
            fact.plugin_pointing = Some(plugin_pointing(&client, agent, &preview.provides, files).await?);
            fact.plugin = Some(preview);
        }
        let Some(name) = change_name(change, kind) else { return Ok(()) };
        let policy = change.on_conflict.unwrap_or(ProfileConflictPolicy::Fail);
        if let Some(named) = copyable(kind) {
            // The name written, always pinned: keep-both asks the agent's own naming (which knows what its write would collide
            // with); otherwise it is the name itself.
            self.moved.refuse_moved(index, agent, named, &[name])?;
            let written = if policy == ProfileConflictPolicy::KeepBoth {
                client.keep_both_name(agent, named, name, self.claimed.of(agent)).await?.name
            } else {
                name.to_owned()
            };
            self.moved.refuse_moved(index, agent, named, &[&written])?;
            self.claimed.claim(index, agent, named, &written)?;
            self.pin(index, "name", written.as_str());
            fact.written_name = Some(written);
        }
        if policy == ProfileConflictPolicy::Replace {
            let id = format!("{kind}:{name}");
            if let Some(existing) = self.snapshot().await?.items.iter().find(|entry| entry.id == id).cloned() {
                self.pin(index, "replaces", existing.revision.as_str());
                fact.replaces = Some(existing);
            }
        }
        Ok(())
    }

    /// `update`, `enable`, `disable`, `delete`, `trust_hook`, `copy`.
    async fn read_item(&mut self, index: usize, change: &ProfileChange, fact: &mut ChangeFacts) -> Result<()> {
        let (client, agent, action) = (self.client, self.agent, change.action);
        let id = need(change.id.as_deref(), "change.id")?;
        let item = &*fact.item.insert(find_item(self.snapshot().await?, agent, id, index)?.clone());
        let echo = |text: &str| clip_text(text, MAX_ECHO_CHARS);
        if let Some(revision) = change.revision.as_deref().filter(|revision| *revision != item.revision) {
            return Err(ToolError::new(
                "PROFILE_CONFLICT",
                format!(
                    "{}: \"{}\" changed since revision {} was read; it is now at {}. Re-read it (get_agent_profile) and check your change still applies.",
                    at_change(index),
                    echo(id),
                    echo(revision),
                    item.revision
                ),
            )
            .into());
        }
        self.pin(index, "revision", item.revision.as_str());
        if action == ProfileAction::Update && change_kind(change) != Some(item.kind) {
            return Err(if matches!(item.kind, ProfileItemKind::Plugin | ProfileItemKind::Marketplace) {
                let many = PROFILE_ITEM_KIND_LABELS[item.kind].many;
                ToolError::new("KIND_NOT_SUPPORTED", format!("{}: {many} cannot be edited; delete it and create it again.", at_change(index))).into()
            } else {
                invalid(format!("{}: \"{}\" is a {}: pass its changes as {}.", at_change(index), echo(id), kind_one(item.kind), item.kind))
            });
        }
        if action == ProfileAction::Update || !matches!(item.kind, ProfileItemKind::Skill | ProfileItemKind::Command) {
            fact.detail = Some(client.item(agent, id).await?);
        }
        if let (Some(mcp), Some(ProfileItemDetail::Mcp { mcp: current, .. })) = (&change.mcp, &fact.detail)
            && let Some(refusal) = update_transport_refusal(mcp, current.transport)
        {
            return Err(invalid(format!("{}: {refusal}", at_change(index))));
        }
        // A delete frees the item's name; a rename frees the old one and takes the new one.
        let named = copyable(item.kind);
        if let (Some(named), ProfileAction::Delete) = (named, action) {
            self.moved.list(agent, named).push(item.name.clone());
        }
        if let (Some(named), ProfileAction::Update) = (named, action)
            && let Some(renamed_to) = change_name(change, item.kind).filter(|renamed_to| *renamed_to != item.name)
        {
            self.moved.refuse_moved(index, agent, named, &[renamed_to])?;
            if self.claimed.has(agent, named, renamed_to) {
                return Err(invalid(format!(
                    "{}: an earlier change of this call already writes the {} \"{}\". Rename to another name, or make the changes in separate calls.",
                    at_change(index),
                    kind_one(item.kind),
                    echo(renamed_to)
                )));
            }
            self.moved.list(agent, named).extend([item.name.clone(), renamed_to.to_owned()]);
        }
        if action == ProfileAction::Copy {
            // What the target gets: converted, named by the target's own keep-both naming.
            let target = *need(change.to_agent.as_ref(), "change.toAgent")?;
            let policy = change.on_conflict.unwrap_or(ProfileConflictPolicy::Fail);
            let copy = client.copy_preview(agent, id, target, policy, self.claimed.of(target)).await?;
            self.moved.refuse_moved(index, target, copy.kind, &[&item.name, &copy.name])?;
            self.claimed.claim(index, target, copy.kind, &copy.name)?;
            self.pin(index, "name", copy.name.as_str());
            if let Some(tree) = &copy.tree {
                self.pin(index, "files", tree_digest(tree));
            }
            fact.copy = Some(copy);
        }
        let reads_files = match item.kind {
            ProfileItemKind::Skill | ProfileItemKind::Command => !matches!(action, ProfileAction::Enable | ProfileAction::Disable | ProfileAction::Copy),
            ProfileItemKind::Plugin => action == ProfileAction::Enable,
            _ => false,
        };
        if reads_files && item.path.is_some() {
            let files = client.item_files(agent, id).await?;
            self.pin(index, "files", tree_digest(&files));
            if let Some(provides) = &files.provides {
                fact.plugin_pointing = Some(plugin_pointing(&client, agent, provides, &files.files).await?);
            }
            fact.files = Some(files);
        }
        // An MCP server turned on or copied elsewhere: does what it holds (secret values merged in daemon-side by id) point at this
        // daemon?
        if item.kind == ProfileItemKind::Mcp && matches!(action, ProfileAction::Enable | ProfileAction::Copy) {
            let check = DaemonMcpCheckRequest { agent, id: Some(id.to_owned()), name: item.name.clone(), ..Default::default() };
            fact.pointing = client.daemon_pointing(&check).await?.reason;
        }
        if let (ProfileAction::Update, Some(mcp)) = (action, &change.mcp) {
            let detail = if let Some(ProfileItemDetail::Mcp { mcp, .. }) = &fact.detail { Some(mcp) } else { None };
            let switched = detail.zip(mcp.transport).is_some_and(|(current, transport)| !same_transport_side(transport, current.transport));
            let kept_url = detail.filter(|_| !switched).and_then(|current| current.url.as_ref());
            let check = DaemonMcpCheckRequest {
                agent,
                id: Some(id.to_owned()),
                name: mcp.name.as_ref().unwrap_or(&item.name).clone(),
                url: mcp.url.as_ref().or(kept_url).filter(|url| !url.is_empty()).cloned(),
                values: Some(plain_values(mcp)),
                env_refs: written_env_refs(mcp),
                transport_switched: switched.then_some(true),
                replaced: replaced_parts(mcp),
            };
            fact.pointing = client.daemon_pointing(&check).await?.reason;
        }
        Ok(())
    }

    async fn read_instructions(&mut self, index: usize, change: &ProfileChange, fact: &mut ChangeFacts) -> Result<()> {
        let current = fact.instructions.insert(self.client.instructions(self.agent).await?);
        let now = &current.info.revision;
        if let Some(revision) = change.revision.as_deref().filter(|revision| revision != now) {
            return Err(ToolError::new(
                "PROFILE_CONFLICT",
                format!(
                    "{}: the instruction file changed since revision {} was read; it is now at {}. Re-read it and merge your change.",
                    at_change(index),
                    quoted(revision),
                    json::quote(now)
                ),
            )
            .into());
        }
        self.pins.insert("instructions.revision".to_owned(), now.clone());
        Ok(())
    }

    async fn read_import(&mut self, index: usize, change: &ProfileChange, fact: &mut ChangeFacts) -> Result<()> {
        let agent = self.agent;
        let import_id = need(change.import_id.as_deref(), "change.importId")?;
        let picks = need(change.picks.as_deref(), "change.picks")?;
        let policy = change.on_conflict.unwrap_or(ProfileConflictPolicy::Fail);
        let detail = self.client.import_detail(agent, import_id, policy, picks, self.claimed.of(agent)).await?;
        let detail = &*fact.import_detail.insert(detail);
        let by_ref: HashMap<&str, _> = detail.candidates.iter().map(|candidate| (candidate.r#ref.as_str(), candidate)).collect();
        let missing: Vec<&String> = picks.iter().filter(|pick| !by_ref.contains_key(pick.as_str())).collect();
        if !missing.is_empty() {
            let named: Vec<String> = missing.iter().take(3).map(|pick| quoted(pick)).collect();
            return Err(invalid(format!("{}: the import has no item {}.", at_change(index), named.join(", "))));
        }
        // In pick order, as the import writes them.
        for pick in picks.iter().map(String::as_str).collect::<IndexSet<_>>() {
            let candidate = by_ref[pick];
            let written = candidate.written_name.as_ref().unwrap_or(&candidate.name);
            let kind = copyable_document(candidate.kind);
            self.moved.refuse_moved(index, agent, kind, &[&candidate.name, written])?;
            self.claimed.claim(index, agent, kind, written)?;
        }
        for candidate in detail.candidates.iter().filter(|candidate| picks.contains(&candidate.r#ref)) {
            self.pin(index, &format!("pick.{}", candidate.r#ref), tree_digest(candidate));
            self.pin(index, &format!("pick.{}.name", candidate.r#ref), candidate.written_name.as_ref().unwrap_or(&candidate.name).as_str());
        }
        if let ProfileImportSource::Git { commit, .. } = &detail.source {
            self.pin(index, "commit", commit.as_deref().unwrap_or("none"));
        }
        Ok(())
    }
}

/// Everything the batch's card shows, read now, and the pins over it. Fails with `PROFILE_CONFLICT` when the agent named a revision
/// that is no longer current (before any card), and with the codes a read answers (ITEM_NOT_FOUND, IMPORT_NOT_FOUND, …).
pub async fn read_batch_facts(api: &dyn DaemonApi, agent: Agent, changes: &[ProfileChange]) -> Result<BatchFacts> {
    let mut reader = BatchReader {
        client: profile_client(api),
        agent,
        snapshot: None,
        claimed: BatchNames::default(),
        moved: BatchNames::default(),
        pins: IndexMap::new(),
    };
    let mut facts = Vec::with_capacity(changes.len());
    for (index, change) in changes.iter().enumerate() {
        let mut fact = ChangeFacts::default();
        match change.action {
            ProfileAction::Create => reader.read_create(index, change, &mut fact).await?,
            ProfileAction::Update
            | ProfileAction::Enable
            | ProfileAction::Disable
            | ProfileAction::Delete
            | ProfileAction::TrustHook
            | ProfileAction::Copy => reader.read_item(index, change, &mut fact).await?,
            ProfileAction::WriteInstructions => reader.read_instructions(index, change, &mut fact).await?,
            ProfileAction::ImportPick => reader.read_import(index, change, &mut fact).await?,
            ProfileAction::ImportScan => {}
        }
        facts.push(fact);
    }
    Ok(BatchFacts { agent, changes: changes.to_vec(), facts, pins: reader.pins })
}

/// Re-read what the card pinned and refuse `PREVIEW_STALE` on any difference, immediately before the first write (nothing has been
/// written yet).
pub async fn verify_pins(api: &dyn DaemonApi, agent: Agent, changes: &[ProfileChange], pins: &IndexMap<String, String>) -> Result<()> {
    const STALE: &str = "PREVIEW_STALE";
    let unpinned: Vec<ProfileChange> = changes.iter().map(|change| ProfileChange { revision: None, ..change.clone() }).collect();
    let current = read_batch_facts(api, agent, &unpinned).await.map_err(|error| match error.downcast_ref::<ToolError>() {
        Some(gone) if matches!(gone.code.as_str(), "ITEM_NOT_FOUND" | "IMPORT_NOT_FOUND" | "INVALID_ARGUMENT") => ToolError::new(
            STALE,
            format!("What the approval card showed no longer exists ({}). Nothing was changed; read the profile again.", gone.message),
        )
        .into(),
        _ => error,
    })?;
    for key in pins.keys().chain(current.pins.keys()).collect::<IndexSet<_>>() {
        if pins.get(key) == current.pins.get(key) {
            continue;
        }
        let what = match rt::re!(r"^c(\d+)\.").exec(key).and_then(|found| found.str(1).parse::<usize>().ok()) {
            Some(index) => {
                let action = changes.get(index).map_or_else(|| "undefined".to_owned(), |change| change.action.to_string());
                format!("change {} ({action})", index + 1)
            }
            None => "the instruction file".to_owned(),
        };
        let field = rt::re!(r"^c\d+\.").replace(key, "");
        return Err(ToolError::new(
            STALE,
            format!("{what} no longer matches what the user approved ({field} changed). Nothing was changed; read it again and call edit_agent_profile again."),
        )
        .into());
    }
    Ok(())
}

// The card

const fn kind_one(kind: ProfileItemKind) -> &'static str {
    match kind {
        ProfileItemKind::Mcp => "MCP server",
        ProfileItemKind::Skill => "skill",
        ProfileItemKind::Plugin => "plugin",
        ProfileItemKind::Marketplace => "plugin marketplace",
        ProfileItemKind::Hook => "hook",
        ProfileItemKind::Command => "command",
    }
}

fn ticked(text: &str) -> String {
    format!("`{}`", clip_text(text, 80))
}

/// Where a marketplace comes from, in one word or URL.
fn source_place(source: &MarketplaceSource) -> String {
    match source {
        MarketplaceSource::Github { repo, .. } => repo.clone(),
        MarketplaceSource::Git { url, .. } => redact_url_credentials(url),
        MarketplaceSource::Path { path } => path.clone(),
    }
}

/// The change in words: "add the skill `x`", "delete the hook `Stop`", …
pub fn change_phrase(agent: Agent, change: &ProfileChange, fact: Option<&ChangeFacts>) -> String {
    let label = CLI_LABELS[agent];
    let target = fact.and_then(|fact| fact.item.as_ref());
    let kind_of = target.map_or("item", |item| kind_one(item.kind));
    let named = ticked(target.map(|item| item.name.as_str()).or(change.id.as_deref()).unwrap_or_default());
    match change.action {
        ProfileAction::Create => match (change_kind(change), change) {
            (Some(ProfileItemKind::Plugin), ProfileChange { plugin: Some(plugin), .. }) => match &plugin.spec {
                Some(spec) => format!("install the plugin {} in {label}", ticked(spec)),
                None => {
                    let part = |name: &Option<String>| ticked(name.as_deref().unwrap_or_default());
                    format!("install the plugin {} from {} in {label}", part(&plugin.plugin), part(&plugin.marketplace))
                }
            },
            (Some(ProfileItemKind::Hook), ProfileChange { hook: Some(hook), .. }) => {
                format!("add a {} hook to {label}", clip_text(hook.event.as_deref().unwrap_or_default(), 40))
            }
            (Some(ProfileItemKind::Marketplace), ProfileChange { marketplace: Some(marketplace), .. }) => {
                let name = marketplace.name.clone().unwrap_or_else(|| source_place(&marketplace.source));
                format!("add the plugin marketplace {} to {label}", ticked(&name))
            }
            (kind, _) => {
                let kind = kind.unwrap_or(ProfileItemKind::Mcp);
                let name = change_name(change, kind).unwrap_or_default();
                let name = if kind == ProfileItemKind::Command { ticked(&format!("/{name}")) } else { ticked(name) };
                format!("add the {} {name} to {label}", kind_one(kind))
            }
        },
        ProfileAction::Update => format!("change the {kind_of} {named} in {label}"),
        ProfileAction::Enable => format!("turn on the {kind_of} {named} in {label}"),
        ProfileAction::Disable => format!("turn off the {kind_of} {named} in {label}"),
        ProfileAction::Delete => format!("delete the {kind_of} {named} from {label}"),
        ProfileAction::TrustHook => format!("trust the hook {named} in {label}"),
        ProfileAction::Copy => format!("copy the {kind_of} {named} from {label} to {}", change.to_agent.map_or("", |to| CLI_LABELS[to])),
        ProfileAction::WriteInstructions => format!("rewrite {label}'s global instructions"),
        ProfileAction::ImportScan => format!("download a Git repository to look for skills to import into {label}"),
        ProfileAction::ImportPick => match change.picks.as_ref().map_or(0, Vec::len) {
            1 => format!("import 1 item into {label}"),
            count => format!("import {count} items into {label}"),
        },
    }
}

fn row_in(label: impl Into<String>, value: impl Into<String>, state: ApprovalPreviewFieldState) -> ApprovalPreviewFieldRow {
    ApprovalPreviewFieldRow { state: Some(state), ..row(label, value) }
}

/// A row for a value that is there and not empty.
fn row_if(label: &str, value: Option<&str>) -> Option<ApprovalPreviewFieldRow> {
    json::non_empty(value).map(|value| row(label, value))
}

/// A tree's files as card sections: text in full (with its hash), executables and binaries flagged.
fn file_sections(files: &[ProfilePreviewFile], prefix: &str) -> Vec<ApprovalPreviewSection> {
    let mut sections = Vec::new();
    for file in files {
        let path = if prefix.is_empty() { file.path.clone() } else { format!("{prefix}/{}", file.path) };
        let flag = match file.flag {
            Some(ProfilePreviewFileFlag::Symlink) => {
                sections.push(caution(format!("{path} is a symbolic link to {}.", clip_text(file.target.as_deref().unwrap_or_default(), 300))));
                continue;
            }
            Some(ProfilePreviewFileFlag::Binary) => Some(ApprovalPreviewFileFlag::Binary),
            Some(ProfilePreviewFileFlag::Executable) => Some(ApprovalPreviewFileFlag::Executable),
            None => None,
        };
        if flag.is_some() {
            sections.push(ApprovalPreviewSection::File { path: path.clone(), size: file.size, sha256: file.sha256.clone(), flag });
        }
        if let Some(text) = &file.text {
            sections.push(ApprovalPreviewSection::Code {
                title: path,
                language: language_of(&file.path).map(str::to_owned),
                text: text.clone(),
                partial: None,
                sha256: Some(file.sha256.clone()),
            });
        }
    }
    sections
}

fn language_of(path: &str) -> Option<&'static str> {
    let ext = rt::re!(r"\.([A-Za-z0-9]+)$").exec(path)?.str(1).to_ascii_lowercase();
    Some(match ext.as_str() {
        "md" => "markdown",
        "json" => "json",
        "sh" | "bash" => "bash",
        "js" | "mjs" => "javascript",
        "ts" => "typescript",
        "py" => "python",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        _ => return None,
    })
}

fn too_large(what: &str) -> rt::Error {
    ToolError::new("PREVIEW_TOO_LARGE", format!("{what} is too large to show the user in full in one approval card. Split the change into smaller calls.")).into()
}

/// Environment variables that make a process load code the variable names (an LD_PRELOAD library, a NODE_OPTIONS `--require`, …): a
/// value here is code that runs inside the server.
fn loads_code(key: &str) -> bool {
    rt::re!(
        r"^(NODE_OPTIONS|NODE_PATH|LD_PRELOAD|LD_LIBRARY_PATH|LD_AUDIT|DYLD_[A-Z_]+|PYTHONPATH|PYTHONSTARTUP|PYTHONHOME|PERL5OPT|PERL5LIB|PERLLIB|RUBYOPT|RUBYLIB|BASH_ENV|ENV|JAVA_TOOL_OPTIONS|_JAVA_OPTIONS|JDK_JAVA_OPTIONS|GIT_SSH_COMMAND|PATH)$",
        "i"
    )
    .test(key)
}

/// The env / header rows of an MCP change.
#[derive(Default)]
struct SecretRows<'a> {
    rows: Vec<ApprovalPreviewFieldRow>,
    asked: Vec<ToolApprovalSecretField>,
    flagged: Vec<&'a str>,
    code_loading: Vec<&'a str>,
}

/// The env / header rows of an MCP change. Every value the AGENT wrote is shown in full: what is approved is what runs (a
/// "secret-looking" value is still shown, flagged, with a caution). Only values the user types in this card (`{ask: true}`) and values
/// already on disk are never shown.
fn secret_rows<'a>(index: usize, field: &str, map: Option<&'a IndexMap<String, SecretInput>>, kept: Option<&Vec<SecretEntryView>>) -> SecretRows<'a> {
    let mut out = SecretRows::default();
    let name = if field == "env" { "env" } else { "header" };
    for SecretEntryView { key, .. } in kept.into_iter().flatten() {
        if !map.is_some_and(|map| map.contains_key(key)) {
            out.rows.push(row_in(format!("{name} {key}"), "unchanged (its value is not shown)", ApprovalPreviewFieldState::Set));
        }
    }
    for (key, value) in map.into_iter().flatten() {
        let label = format!("{name} {key}");
        match value {
            SecretInput::Remove => out.rows.push(row(label, "removed")),
            SecretInput::Ask { .. } => {
                out.rows.push(row_in(label, "you type it in this card", ApprovalPreviewFieldState::Asked));
                out.asked.push(ToolApprovalSecretField { key: format!("c{index}.{field}.{key}"), label: format!("{key} ({name})") });
            }
            SecretInput::Value(value) => {
                let secret_looking = looks_like_secret(key, value);
                out.rows.push(row_in(label, value, if secret_looking { ApprovalPreviewFieldState::Flagged } else { ApprovalPreviewFieldState::Set }));
                if secret_looking {
                    out.flagged.push(key);
                }
                if field == "env" && loads_code(key) {
                    out.code_loading.push(key);
                }
            }
        }
    }
    out
}

fn pointing_warning(name: &str, reason: Option<DaemonPointingReason>) -> Option<ApprovalPreviewSection> {
    let why = match reason? {
        DaemonPointingReason::Bearer => "it carries this Orquester's own credential",
        DaemonPointingReason::Url => "its URL is this Orquester's own /mcp",
        DaemonPointingReason::Name => "it is named \"orquester\"",
    };
    Some(danger(format!(
        "The MCP server \"{}\" points at this Orquester ({why}): it gives chats full control of Orquester without approvals. Orquester turns it off inside its own chats.",
        clip_text(name, 80)
    )))
}

/// A command line as a shell would take it.
fn command_line<'w>(command: &'w str, args: impl IntoIterator<Item = &'w String>) -> String {
    std::iter::once(command).chain(args.into_iter().map(String::as_str)).map(shell_word).collect::<Vec<_>>().join(" ")
}

fn shell_word(word: &str) -> String {
    if rt::re!(r"^[A-Za-z0-9_@%+=:,./-]+$").test(word) { word.to_owned() } else { format!("'{}'", word.replace('\'', "'\\''")) }
}

/// An MCP server's part of the card, and the values it asks for.
fn mcp_sections(agent: Agent, index: usize, mcp: &McpChange, fact: &ChangeFacts) -> (Vec<ApprovalPreviewSection>, Vec<ToolApprovalSecretField>) {
    let current = if let Some(ProfileItemDetail::Mcp { mcp, .. }) = &fact.detail { Some(mcp) } else { None };
    let transport = mcp
        .transport
        .or(current.map(|current| current.transport))
        .unwrap_or(if mcp.url.is_some() { McpTransport::Http } else { McpTransport::Stdio });
    let stdio = transport == McpTransport::Stdio;
    let given = json::non_empty(mcp.name.as_deref());
    // keep-both over a taken name: the adapter writes the suffixed name.
    let name = fact.written_name.as_deref().or(mcp.name.as_deref()).or(current.map(|current| current.name.as_str())).unwrap_or_default();
    let mut shown_name = name.to_owned();
    if let Some((current, _)) = current.zip(given).filter(|(current, given)| *given != current.name) {
        shown_name.push_str(&format!(" (renamed from {})", current.name));
    }
    if let Some((_, given)) = json::non_empty(fact.written_name.as_deref()).zip(given).filter(|(written, given)| written != given) {
        shown_name.push_str(&format!(" (\"{given}\" is taken: keep-both)"));
    }
    let mut rows = vec![row("Name", shown_name), row("Transport", transport.to_string())];
    // What the server already holds, when it stays on the same side (stdio or remote).
    let carried = current.filter(|current| (current.transport == McpTransport::Stdio) == stdio);
    let mut command = None;
    let secrets = if stdio {
        let program = mcp.command.as_deref().or(carried.and_then(|current| current.command.as_deref())).unwrap_or_default();
        let args = mcp.args.as_ref().or(carried.and_then(|current| current.args.as_ref()));
        command = Some(code("Command it runs", "bash", command_line(program, args.into_iter().flatten())));
        let cwd = match &mcp.cwd {
            Some(cwd) => cwd.as_deref(),
            None => carried.and_then(|current| current.cwd.as_deref()),
        };
        rows.extend(row_if("Working directory", cwd));
        secret_rows(index, "env", mcp.env.as_ref(), carried.and_then(|current| current.env.as_ref()))
    } else {
        // A URL the agent wrote is shown as written; one already on disk has its credentials hidden.
        let url = mcp.url.clone().or_else(|| carried?.url.as_deref().map(redact_url_credentials)).unwrap_or_default();
        rows.push(row("URL", url));
        secret_rows(index, "headers", mcp.headers.as_ref(), carried.and_then(|current| current.headers.as_ref()))
    };
    let SecretRows { rows: secret_rows, asked, flagged, code_loading } = secrets;
    rows.extend(secret_rows);
    let mut advanced = current.and_then(|current| current.advanced.clone()).unwrap_or_default();
    advanced.extend(mcp.advanced.iter().flatten().map(|(key, value)| (key.clone(), value.clone())));
    json::order_keys(&mut advanced);
    rows.extend(advanced.into_iter().filter(|(_, value)| !value.is_null()).map(|(key, value)| match value {
        Value::String(value) => row(key, value),
        value => row(key, json::stringify(&value)),
    }));
    let mut sections = vec![fields(format!("MCP server {name}"), rows)];
    sections.extend(command);
    if !flagged.is_empty() {
        let looks = if flagged.len() == 1 { "looks" } else { "look" };
        sections.push(caution(format!(
            "{} {looks} like a secret the agent wrote in plain text: it is shown above and stays in this chat's transcript. Deny and ask for {{ask: true}} to type it here instead.",
            flagged.join(", ")
        )));
    }
    if !code_loading.is_empty() {
        let makes = if code_loading.len() == 1 { "makes" } else { "make" };
        sections.push(danger(format!(
            "{} {makes} the server's process load the code or search path it names: read the value above before approving.",
            code_loading.join(", ")
        )));
    }
    sections.extend(pointing_warning(name, fact.pointing));
    if !asked.is_empty() {
        sections.push(text(format!(
            "The values you type here go straight into {}'s config; the agent never sees them. Don't enter this Orquester's own credential.",
            CLI_LABELS[agent]
        )));
    }
    (sections, asked)
}

/// A skill's frontmatter as `writeSkill` writes it: its `name` key is its directory name (in place, or first).
fn skill_frontmatter(frontmatter: &Map<String, Value>, name: &str) -> Map<String, Value> {
    let name = Value::from(name);
    let mut out = Map::new();
    if !frontmatter.contains_key("name") {
        out.insert("name".to_owned(), name.clone());
    }
    out.extend(frontmatter.clone());
    out.insert("name".to_owned(), name);
    out
}

fn item_fields(item: &ProfileItem) -> ApprovalPreviewSection {
    let mut rows = vec![
        row("Kind", PROFILE_ITEM_KIND_LABELS[item.kind].one),
        row("Name", &item.name),
        row("Source", &item.source.label),
        row("Now", if item.enabled { "on" } else { "off" }),
    ];
    rows.extend(json::non_empty(item.description.as_deref()).map(|description| row("Description", clip_text(description, 500))));
    rows.extend(row_if("Path", item.path.as_deref()));
    untitled_fields(rows)
}

fn detail_sections(detail: Option<&ProfileItemDetail>) -> Vec<ApprovalPreviewSection> {
    match detail {
        Some(ProfileItemDetail::Hook { hook, .. }) => {
            let mut rows = vec![row("Event", &hook.event)];
            rows.extend(row_if("Matcher", hook.matcher.as_deref()));
            vec![untitled_fields(rows), code("Command it runs", "bash", &hook.command)]
        }
        Some(ProfileItemDetail::Mcp { mcp, .. }) => {
            let mut rows = vec![row("Transport", mcp.transport.to_string())];
            rows.extend(json::non_empty(mcp.url.as_deref()).map(|url| row("URL", redact_url_credentials(url))));
            rows.extend(mcp.env.iter().flatten().chain(mcp.headers.iter().flatten()).map(|entry| row(&entry.key, "set")));
            let mut sections = vec![untitled_fields(rows)];
            if let Some(command) = json::non_empty(mcp.command.as_deref()) {
                sections.push(code("Command it runs", "bash", command_line(command, mcp.args.iter().flatten())));
            }
            sections
        }
        Some(ProfileItemDetail::Plugin { plugin, .. }) => {
            let mut rows = vec![row("Plugin", &plugin.id)];
            rows.extend(row_if("Version", plugin.version.as_deref()));
            rows.extend(row_if("Marketplace", plugin.marketplace.as_deref()));
            vec![untitled_fields(rows)]
        }
        Some(ProfileItemDetail::Marketplace { marketplace, .. }) => {
            let kind = match &marketplace.source {
                MarketplaceSource::Github { .. } => "github",
                MarketplaceSource::Git { .. } => "git",
                MarketplaceSource::Path { .. } => "path",
            };
            vec![untitled_fields(vec![row("Marketplace", &marketplace.name), row("Source", format!("{kind} {}", source_place(&marketplace.source)))])]
        }
        Some(ProfileItemDetail::Skill { .. } | ProfileItemDetail::Command { .. }) | None => Vec::new(),
    }
}

/// What a plugin ships, as a card section: hooks with their commands, MCP servers with their command lines; and the warnings they call
/// for.
fn provides_sections(provides: &ProfilePluginProvides, pointing: Option<&[PluginPointing]>) -> Vec<ApprovalPreviewSection> {
    let added = |label: String, detail: Option<String>| ApprovalPreviewChange { label, change: ApprovalPreviewChangeKind::Added, detail };
    let mut items: Vec<ApprovalPreviewChange> = Vec::new();
    items.extend(provides.skills.iter().map(|name| added(format!("skill {name}"), None)));
    items.extend(provides.commands.iter().map(|name| added(format!("command /{name}"), None)));
    items.extend(provides.agents.iter().map(|name| added(format!("agent {name}"), None)));
    items.extend(provides.hooks.iter().map(|hook| {
        let matcher = json::non_empty(hook.matcher.as_deref()).map(|matcher| format!(" ({matcher})")).unwrap_or_default();
        added(format!("hook {}{matcher}", hook.event), Some(hook.command.clone()))
    }));
    items.extend(provides.mcp_servers.iter().map(|server| {
        let detail = server.url.clone().unwrap_or_else(|| {
            let env = if server.env_keys.is_empty() { String::new() } else { format!(" (env: {})", server.env_keys.join(", ")) };
            command_line(server.command.as_deref().unwrap_or_default(), server.args.iter().flatten()) + &env
        });
        added(format!("MCP server {}", server.name), Some(detail))
    }));
    let mut sections = vec![ApprovalPreviewSection::Changes { title: "What it provides".to_owned(), items }];
    if !provides.hooks.is_empty() {
        sections.push(caution("Its hooks run their commands on every matching event in every chat of this agent."));
    }
    sections.extend(pointing.into_iter().flatten().filter_map(|flagged| pointing_warning(&flagged.name, Some(flagged.reason))));
    sections
}

fn plugin_sections(plugin: &ProfilePluginPreviewResponse, pointing: Option<&[PluginPointing]>) -> Result<Vec<ApprovalPreviewSection>> {
    let outside = plugin.outside_checkout == Some(true);
    let mut rows = vec![row("Plugin", &plugin.plugin), row("Marketplace", &plugin.marketplace)];
    rows.extend(row_if("Version", plugin.version.as_deref()));
    rows.push(if outside {
        row_in("Marketplace commit", "plugin directory is outside the pinned checkout (not pinned)", ApprovalPreviewFieldState::Flagged)
    } else {
        row("Marketplace commit", plugin.commit.as_deref().unwrap_or("not a git checkout"))
    });
    let mut sections = vec![untitled_fields(rows)];
    let tree = match &plugin.source {
        ProfilePluginPreviewSource::Local(tree) => tree,
        ProfilePluginPreviewSource::Remote { description, .. } => {
            sections.push(danger(format!(
                "The plugin's files come from {}, fetched when it is installed: Orquester cannot show them here. Approve only if you trust that source.",
                clip_text(description, 300)
            )));
            return Ok(sections);
        }
        ProfilePluginPreviewSource::Unavailable { reason } => {
            sections.push(danger(format!("{reason} Approve only if you trust this plugin.")));
            return Ok(sections);
        }
    };
    if outside {
        sections.push(danger(
            "The plugin's directory lies outside the marketplace's checkout: the commit shown does not pin its files. They are shown below as they are now.",
        ));
    }
    if !tree.complete {
        return Err(too_large(&format!("The plugin {}", plugin.plugin)));
    }
    sections.extend(provides_sections(&plugin.provides, pointing));
    sections.extend(file_sections(&tree.files, ""));
    Ok(sections)
}

/// A markdown item's file, as the card names it.
fn document_file(kind: ProfileDocumentKind, name: &str) -> String {
    match kind {
        ProfileDocumentKind::Skill => format!("{name}/SKILL.md"),
        ProfileDocumentKind::Command => format!("commands/{name}.md"),
    }
}

/// The document kind a change carries, with the change of it.
fn document_change(change: &ProfileChange) -> Option<(ProfileDocumentKind, &DocumentChange)> {
    [ProfileDocumentKind::Skill, ProfileDocumentKind::Command].into_iter().find_map(|kind| Some((kind, change.document(kind)?)))
}

/// The cards' part of one batch, being built.
struct Card<'a> {
    agent: Agent,
    sections: Vec<ApprovalPreviewSection>,
    secret_fields: Vec<ToolApprovalSecretField>,
    batch: &'a BatchFacts,
}

impl Card<'_> {
    fn mcp(&mut self, index: usize, mcp: &McpChange, fact: &ChangeFacts) {
        let (sections, asked) = mcp_sections(self.agent, index, mcp, fact);
        self.sections.extend(sections);
        self.secret_fields.extend(asked);
    }

    fn create(&mut self, index: usize, change: &ProfileChange, fact: &ChangeFacts) -> Result<()> {
        let agent = self.agent;
        if let Some(mcp) = &change.mcp {
            self.mcp(index, mcp, fact);
        } else if let Some((kind, doc)) = document_change(change) {
            let name = doc.name.as_deref().unwrap_or_default();
            // keep-both over a taken name: the adapter writes the suffixed name.
            let written = fact.written_name.as_deref().unwrap_or(name);
            let none = Map::new();
            let frontmatter = doc.frontmatter.as_ref().unwrap_or(&none);
            let frontmatter = if kind == ProfileDocumentKind::Skill { skill_frontmatter(frontmatter, written) } else { frontmatter.clone() };
            if written != name {
                self.sections.push(text(format!("\"{}\" is taken, so it is written as \"{written}\" (onConflict: keep-both).", clip_text(name, 80))));
            }
            let whole = document_text(agent, &frontmatter, doc.body.as_deref().unwrap_or_default())?;
            self.sections.push(code(document_file(kind, written), "markdown", whole));
        } else if let Some(hook) = &change.hook {
            let event = hook.event.as_deref().unwrap_or_default();
            let mut rows = vec![row("Event", event)];
            rows.extend(row_if("Matcher", hook.matcher.as_ref().and_then(Option::as_deref)));
            rows.extend(hook.timeout_sec.flatten().filter(|seconds| *seconds != 0.0).map(|seconds| row("Timeout", format!("{} s", rt::num::to_string(seconds)))));
            self.sections.extend([
                untitled_fields(rows),
                code("Command it runs", "bash", hook.command.as_deref().unwrap_or_default()),
                caution(format!("The command runs on every {} event in every {} chat.", clip_text(event, 40), CLI_LABELS[agent])),
            ]);
        } else if let Some(plugin) = &change.plugin {
            if let Some(spec) = &plugin.spec {
                self.sections.push(danger(format!(
                    "OpenCode loads {} as code (an npm package or a local file) in every OpenCode session. Orquester cannot show its contents here.",
                    ticked(spec)
                )));
            } else {
                self.sections.extend(plugin_sections(need(fact.plugin.as_ref(), "the plugin preview")?, fact.plugin_pointing.as_deref())?);
            }
        } else if let Some(marketplace) = &change.marketplace {
            let mut rows: Vec<ApprovalPreviewFieldRow> = row_if("Name", marketplace.name.as_deref()).into_iter().collect();
            let (place, ref_) = match &marketplace.source {
                MarketplaceSource::Github { repo, ref_ } => (format!("GitHub {repo}"), ref_.as_deref()),
                MarketplaceSource::Git { url, ref_ } => (url.clone(), ref_.as_deref()),
                MarketplaceSource::Path { path } => (path.clone(), None),
            };
            let local = matches!(marketplace.source, MarketplaceSource::Path { .. });
            rows.push(row("Source", place));
            rows.extend(row_if("Ref", ref_));
            rows.push(row("Commit", if local { "the directory as it is" } else { "whatever the source holds when it is added" }));
            self.sections.extend([
                untitled_fields(rows),
                danger(if local {
                    "This approval does not pin the directory: Orquester cannot show the marketplace's contents before it is added, and they may change after."
                } else {
                    "This approval does not pin a commit: Orquester cannot show the marketplace's contents before it is added, and the source may hold something else by then."
                }),
                text("Adding a marketplace installs nothing by itself: each plugin from it gets its own approval card, showing its files with the marketplace's commit pinned."),
            ]);
        }
        Ok(())
    }

    fn update(&mut self, index: usize, change: &ProfileChange, fact: &ChangeFacts) -> Result<()> {
        if let Some(mcp) = &change.mcp {
            self.mcp(index, mcp, fact);
        } else if let Some((kind, patch)) = document_change(change) {
            // The new document the update writes: the current one with the patch applied (frontmatter merged).
            let Some(ProfileItemDetail::Skill { document, .. } | ProfileItemDetail::Command { document, .. }) = &fact.detail else { return Ok(()) };
            let current = as_frontmatter(&document.frontmatter);
            let merged = match &patch.frontmatter {
                Some(patch) => merge_frontmatter(&current, &as_frontmatter(patch)),
                None => current,
            };
            let merged = frontmatter_to_json(&merged);
            let name = match &patch.name {
                Some(name) => name,
                None => &need(fact.item.as_ref(), "the item")?.name,
            };
            let file = document_file(kind, name);
            let before = document_text(self.agent, &document.frontmatter, &document.body)?;
            let merged = if kind == ProfileDocumentKind::Skill { skill_frontmatter(&merged, name) } else { merged };
            let after = document_text(self.agent, &merged, patch.body.as_ref().unwrap_or(&document.body))?;
            self.sections.push(diff(format!("{file} — changes"), unified_diff(&before, &after, &format!("a/{file}"), &format!("b/{file}"))));
            self.sections.push(code(format!("{file} — as it will be"), "markdown", after));
            let files = fact.files.iter().filter(|_| kind == ProfileDocumentKind::Skill).flat_map(|files| &files.files);
            let others: Vec<&str> = files.map(|entry| entry.path.as_str()).filter(|path| *path != "SKILL.md").collect();
            if !others.is_empty() {
                self.sections.push(text(format!("Its other files stay as they are: {}.", others.join(", "))));
            }
        } else if let (Some(hook), Some(ProfileItemDetail::Hook { hook: current, .. })) = (&change.hook, &fact.detail) {
            let mut rows = vec![row("Event", hook.event.as_ref().unwrap_or(&current.event))];
            if let Some(matcher) = json::non_empty(hook.matcher.as_ref().unwrap_or(&current.matcher).as_deref()) {
                rows.push(row("Matcher", matcher));
            } else if let Some(was) = json::non_empty(current.matcher.as_deref()) {
                rows.push(row("Matcher", format!("removed, so it runs on every such event (was {was})")));
            }
            let timeout = hook.timeout_sec.unwrap_or(current.timeout_sec);
            let seconds = |value: Option<f64>| {
                value.filter(|value| *value != 0.0).map_or_else(|| "the default".to_owned(), |value| format!("{} s", rt::num::to_string(value)))
            };
            if timeout != current.timeout_sec {
                rows.push(row("Timeout", format!("{} (was {})", seconds(timeout), seconds(current.timeout_sec))));
            } else if timeout.is_some_and(|value| value != 0.0) {
                rows.push(row("Timeout", seconds(timeout)));
            }
            let command = hook.command.as_ref().unwrap_or(&current.command);
            self.sections.extend([
                untitled_fields(rows),
                diff("Command", unified_diff(&format!("{}\n", current.command), &format!("{command}\n"), "a/command", "b/command")),
                code("Command it will run", "bash", command),
            ]);
        }
        Ok(())
    }

    /// `enable`, `disable`, `delete`, `trust_hook`, `copy`.
    fn item(&mut self, change: &ProfileChange, fact: &ChangeFacts) -> Result<()> {
        let label = CLI_LABELS[self.agent];
        let item = need(fact.item.as_ref(), "the item")?;
        let to = change.to_agent.map_or("", |to| CLI_LABELS[to]);
        let whole = || format!("The {} {}", kind_one(item.kind), item.name);
        self.sections.push(item_fields(item));
        self.sections.extend(detail_sections(fact.detail.as_ref()));
        if let Some(files) = &fact.files {
            if let Some(unreadable) = json::non_empty(files.unreadable.as_deref()) {
                // A plugin whose cache is gone: say so, and let the user decide.
                self.sections.push(danger(format!(
                    "{}: Orquester cannot show what this plugin ships. Approve only if you trust it.",
                    clip_text(unreadable, 200)
                )));
            } else if !files.complete {
                return Err(too_large(&whole()));
            } else if let Some(provides) = &files.provides {
                // An installed plugin turned on: what it ships (its files are pinned); a skill or command: every file.
                self.sections.extend(provides_sections(provides, fact.plugin_pointing.as_deref()));
            } else {
                self.sections.extend(file_sections(&files.files, if item.kind == ProfileItemKind::Skill { &item.name } else { "" }));
            }
        }
        if let Some(copy) = &fact.copy {
            let was = if copy.name == item.name { String::new() } else { format!(" (converted or kept both: was \"{}\")", item.name) };
            self.sections.push(fields(format!("As written to {to}"), vec![row("Name", format!("{}{was}", copy.name))]));
            if !copy.notes.is_empty() {
                self.sections.push(text(clipped_notes(&copy.notes)));
            }
            if let Some(tree) = &copy.tree {
                if !tree.complete {
                    return Err(too_large(&whole()));
                }
                self.sections.extend(file_sections(&tree.files, if copy.kind == ProfileCopyableKind::Skill { &copy.name } else { "" }));
            }
        }
        if item.kind == ProfileItemKind::Mcp {
            self.sections.extend(pointing_warning(&item.name, fact.pointing));
        }
        self.sections.push(text(match change.action {
            ProfileAction::Delete => {
                let uninstalled = if item.kind == ProfileItemKind::Plugin { " (the plugin is uninstalled)" } else { "" };
                format!("It is removed from {label}'s config{uninstalled}. Orquester keeps a backup of every file it rewrites.")
            }
            ProfileAction::TrustHook => format!("{label} will run this command on every matching event."),
            ProfileAction::Copy => format!(
                "A copy converted for {to} is added there (onConflict: {}); MCP secret values move inside Orquester, never through the agent.",
                change.on_conflict.unwrap_or(ProfileConflictPolicy::Fail)
            ),
            ProfileAction::Enable => format!("Every {label} chat loads it again."),
            _ => format!("{label} chats stop loading it."),
        }));
        Ok(())
    }

    fn instructions(&mut self, change: &ProfileChange, fact: &ChangeFacts) -> Result<()> {
        let current = need(fact.instructions.as_ref(), "the instruction file")?;
        let path = &current.info.path;
        let name = path.rsplit('/').next().unwrap_or("instructions");
        let changed = unified_diff(&current.text, change.text.as_deref().unwrap_or_default(), &format!("a/{name}"), &format!("b/{name}"));
        self.sections.extend([
            untitled_fields(vec![row("File", path), row("Revision", json::non_empty(Some(&current.info.revision)).unwrap_or("(new file)"))]),
            diff(name, changed),
            text(format!("Every {} chat reads this file.", CLI_LABELS[self.agent])),
        ]);
        Ok(())
    }

    fn import_pick(&mut self, change: &ProfileChange, fact: &ChangeFacts) -> Result<()> {
        let label = CLI_LABELS[self.agent];
        let detail = need(fact.import_detail.as_ref(), "the import")?;
        self.sections.push(untitled_fields(match &detail.source {
            ProfileImportSource::Git { url, ref_, commit } => {
                let mut rows = vec![row("Repository", redact_url_credentials(url))];
                rows.extend(row_if("Ref", ref_.as_deref()));
                rows.push(row("Commit", commit.as_deref().unwrap_or("unknown")));
                rows
            }
            ProfileImportSource::Upload { name } => vec![row("Upload", name)],
        }));
        let picks = change.picks.as_deref().unwrap_or_default();
        for candidate in detail.candidates.iter().filter(|candidate| picks.contains(&candidate.r#ref)) {
            if !candidate.complete {
                return Err(too_large(&format!("The import item {}", candidate.name)));
            }
            let written = candidate.written_name.as_ref().unwrap_or(&candidate.name);
            let status = if *written != candidate.name {
                format!("\"{}\" is taken in {label}, so it is written as \"{written}\" (onConflict: keep-both).", clip_text(&candidate.name, 80))
            } else if candidate.exists {
                format!("{label} already has one by that name (onConflict: {}).", change.on_conflict.unwrap_or(ProfileConflictPolicy::Fail))
            } else {
                format!("New in {label}.")
            };
            self.sections.push(titled_text(format!("{} {written}", kind_one(candidate.kind.into())), status));
            if let Some(notes) = candidate.notes.as_deref().filter(|notes| !notes.is_empty()) {
                self.sections.push(text(format!("As imported: {}", clipped_notes(notes))));
            }
            self.sections.extend(file_sections(&candidate.files, if candidate.kind == ProfileDocumentKind::Skill { written } else { "" }));
        }
        Ok(())
    }

    /// One change's part: what it does, in words, then what it writes.
    fn change(&mut self, index: usize, change: &ProfileChange) -> Result<()> {
        let fact = need(self.batch.facts.get(index), "the change's facts")?;
        let phrase = change_phrase(self.agent, change, Some(fact));
        let heading = format!("{}{}.", phrase[..1].to_ascii_uppercase(), &phrase[1..]);
        let title = (self.batch.changes.len() > 1).then(|| format!("{}.", index + 1));
        self.sections.push(ApprovalPreviewSection::Text { title, text: heading, partial: None });
        if let Some(replaces) = &fact.replaces {
            self.sections
                .push(caution(format!("It replaces the existing {} \"{}\" (onConflict: replace).", kind_one(replaces.kind), clip_text(&replaces.name, 80))));
        }
        match change.action {
            ProfileAction::Create => self.create(index, change, fact),
            ProfileAction::Update => self.update(index, change, fact),
            ProfileAction::Enable | ProfileAction::Disable | ProfileAction::Delete | ProfileAction::TrustHook | ProfileAction::Copy => self.item(change, fact),
            ProfileAction::WriteInstructions => self.instructions(change, fact),
            ProfileAction::ImportScan => {
                self.sections.extend([
                    untitled_fields(vec![row("Repository", change.url.as_deref().unwrap_or_default())]),
                    caution(
                        "Orquester downloads this repository from the network to list what it holds. Nothing is installed: importing an item needs another approval showing its files.",
                    ),
                ]);
                Ok(())
            }
            ProfileAction::ImportPick => self.import_pick(change, fact),
        }
    }
}

fn clipped_notes(notes: &[String]) -> String {
    notes.iter().map(|note| clip_text(note, 300)).collect::<Vec<_>>().join(" ")
}

/// The card for the whole batch, from facts read now. Fails with `PREVIEW_TOO_LARGE`.
pub fn build_preview(batch: &BatchFacts, caller: &ToolCaller) -> Result<ApprovalPreview> {
    let BatchFacts { agent, changes, facts, pins } = batch;
    let agent = *agent;
    let who = agent_label(caller);
    let targets: IndexSet<Agent> = std::iter::once(agent).chain(changes.iter().filter_map(|change| change.to_agent)).collect();
    let mut card = Card { agent, sections: Vec::new(), secret_fields: Vec::new(), batch };
    if changes.len() > 1 {
        let item = |(index, change): (usize, &ProfileChange)| ApprovalPreviewChange {
            label: format!("{}. {}", index + 1, change_phrase(agent, change, facts.get(index))),
            change: match change.action {
                ProfileAction::Delete => ApprovalPreviewChangeKind::Removed,
                ProfileAction::Create | ProfileAction::ImportPick | ProfileAction::Copy => ApprovalPreviewChangeKind::Added,
                _ => ApprovalPreviewChangeKind::Changed,
            },
            detail: None,
        };
        card.sections.push(ApprovalPreviewSection::Changes { title: format!("{} changes", changes.len()), items: changes.iter().enumerate().map(item).collect() });
    }
    for (index, change) in changes.iter().enumerate() {
        card.change(index, change)?;
    }
    let target_labels = targets.iter().map(|target| CLI_LABELS[*target]).collect::<Vec<_>>().join(" and ");
    let verb = match changes.as_slice() {
        [change] => change_phrase(agent, change, facts.first()),
        _ => format!("make {} changes to {target_labels}'s profile", changes.len()),
    };
    Ok(ApprovalPreview {
        title: format!("{who} wants to {verb}"),
        scope_label: format!("Global — every {target_labels} chat"),
        sections: card.sections,
        secret_fields: (!card.secret_fields.is_empty()).then_some(card.secret_fields),
        pins: Some(pins.clone()),
        ..Default::default()
    })
}

/// The card preview for `edit_agent_profile` (validation, reads, card).
pub async fn edit_preview(agent: Agent, changes: &[ProfileChange], ctx: &ScopeContext) -> Result<ApprovalPreview> {
    validate_changes(agent, changes, &ctx.caller)?;
    build_preview(&read_batch_facts(&*ctx.api, agent, changes).await?, &ctx.caller)
}
