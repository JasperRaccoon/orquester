//! Port of apps/daemon/src/session-profiles/imports.ts
//!
//! Agent Profiles, filling a profile (spec §4.5). Everything here gathers what an import brings (outside the profile's queue: exports from
//! Global, git clones, uploads), then hands it to ONE store mutation (`store.import_items`, under the profile's queue and revision). Nothing
//! here writes a Global config or an agent's plugin directory.
//!
//! - **Import from Global**: an agent's own items through Agent config ([`SessionProfileGlobalConfig`], the `AgentProfileService`): skills,
//!   commands and MCP servers exported with their real secret values (`export_item`) and given the requested scope (default all agents); when
//!   that scope is ONE agent other than the source, frontmatter is mapped with `map_frontmatter` and an MCP server's settings with the Agent
//!   config converter (`convert.rs`), their notes kept. Hooks (`read_item`) and plugins keep their agent. Instructions replace or append.
//! - **Git / .zip / .md**: the Agent config scan pipeline (`agent_profile/import.rs`) with the `portable` target: candidates are what the
//!   profile gets (commands stay commands); `exists` is checked against the profile; a scan can only be taken by the profile that opened it.
//! - **Copy from profile**: items of another profile with their files, plugin caches and secret values (one `store.snapshot_source` under the
//!   source's queue), keeping their scope and on/off state.
//! - **Plugins**: a marketplace plugin (Agent config's `plugin_source`: a folder of the marketplace's checkout, or a remote source cloned with
//!   the importer's safe `git clone`), or an installed Global plugin (OpenCode: a plugin file), copied whole into the profile's own cache
//!   (`plugins/<itemId>/`). Provenance (marketplace, version, commit, URL) is recorded on the item.
//! - **Export / import a profile**: `export.rs`.
//!
//! Every temp directory lives under `work_dir` (Agent config's imports dir, whose import store sweeps a leaked one after its TTL) and is
//! removed when the request ends. Portable items carry REAL secret values: never logged, never returned.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_1::agent_profile::convert::{
    ProfileConverter, ProfileConverterOptions, create_profile_converter, dropped_keys_note, map_frontmatter,
};
use orq_agent_profile_1::agent_profile::import::{ImportTarget, ProfileImportStore, ProfileImportTake};
use orq_agent_profile_1::agent_profile::preview_reads::{installed_plugin_root, read_git_commit};
use orq_agent_profile_adapters_2::agent_profile::adapters::claude::plugins::catalog_plugin_source;
use orq_agent_profile_import_1::agent_profile::import::git_clone::{GitCloneFn, GitCloneOptions, default_git_clone};
use orq_agent_profile_import_1::agent_profile::import::git_url::parse_git_import_url;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    PluginFetchSource, PluginSource, PluginSourceLocation, PortableItem, PortableMcpServer,
};
use orq_agent_profile_infra_1::agent_profile::errors::{AgentProfileError, profile_errors};
use orq_agent_profile_infra_1::agent_profile::infra::frontmatter::{Frontmatter, FrontmatterYamlOptions, parse_markdown_document};
use orq_agent_profile_infra_1::agent_profile::infra::tree::{CopyTreeOptions, copy_tree};
use orq_api_5::api_pkg::{
    AGENT_PROFILE_AGENT_LABELS, AddSessionProfilePluginRequest, AgentProfileSnapshot, CopySessionProfileItemsRequest, HookDraft,
    ImportSessionProfileFromGlobalRequest, McpTransport, ProfileDocumentKind, ProfileImportScanResponse, ProfileInstructionsResponse,
    ProfileItem, ProfileItemDetail, ProfileItemKind, ProfileItemSourceType, SessionProfileAgentId, SessionProfileAgentScope,
    SessionProfileGlobalInstructions, SessionProfileGlobalItem, SessionProfileGlobalSourceResponse, SessionProfileImportConflictPolicy,
    SessionProfileItemKind, SessionProfilePluginDraft, SessionProfilePluginSourceRequest, TakeSessionProfileImportRequest,
};
use orq_config_3::config_pkg::{
    SessionProfileItemEntry, SessionProfileItemRecordBody, SessionProfileMcpTransport, SessionProfilePluginSourceRecord,
    SessionProfilePluginSourceType, SessionProfileScopeRecord, read_session_profile_plugin_source,
};
use orq_root_3::session_profiles::errors::session_profile_errors as errors;
use orq_root_3::session_profiles::files::{PLUGIN_TREE_CAPS, measure_tree};
use orq_root_3::session_profiles::layout::{PROFILE_SKILL_FILE, profile_layout};
use orq_session_profiles_1::session_profiles::export::{build_profile_export, export_file_name, read_profile_export};
use orq_session_profiles_1::session_profiles::store::{
    ImportedStoredItems, SessionProfileImportEntry, SessionProfileImportInstructions, SessionProfileImportOptions, SessionProfileSnapshot,
    SessionProfileStore, StoredSessionProfile, scope_record,
};
use rt::date::Date;
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::json::{self, Map, Value};
use rt::path::{basename, dirname, join};
use rt::{Error, str16};
use std::cell::RefCell;
use std::rc::Rc;

/// What Import from Global and the plugin flow read of an agent's Global setup: the `AgentProfileService`, which implements it in
/// `agent_profile/service.rs`.
#[async_trait(?Send)]
pub trait SessionProfileGlobalConfig {
    /// The agent's items and instructions as they are now.
    async fn snapshot(&self, agent: SessionProfileAgentId) -> rt::Result<AgentProfileSnapshot>;
    /// One item with its content.
    async fn read_item(&self, agent: SessionProfileAgentId, id: &str) -> rt::Result<ProfileItemDetail>;
    /// The agent's global instruction file.
    async fn read_instructions(&self, agent: SessionProfileAgentId) -> rt::Result<ProfileInstructionsResponse>;
    /// REAL secret values; a skill's `dir` is the caller's to remove.
    async fn export_item(&self, agent: SessionProfileAgentId, id: &str) -> rt::Result<PortableItem>;
    /// Where a marketplace plugin's files are before it is installed.
    async fn plugin_source(&self, agent: SessionProfileAgentId, marketplace: &str, plugin: &str) -> rt::Result<PluginSourceLocation>;
}

/// The Agent config scan pipeline with the `portable` target (TS passes `"portable"` as each method's first argument):
/// `Rc<ProfileImportStore>` coerces to `Rc<dyn SessionProfileScanner>`.
#[async_trait(?Send)]
pub trait SessionProfileScanner {
    /// Clones `url` and lists what it holds.
    async fn scan_git(&self, url: &str) -> rt::Result<ProfileImportScanResponse>;
    /// Reads an uploaded `.zip` or `.md`; `file_path` stays the caller's.
    async fn scan_upload(&self, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse>;
    /// The picked items, unconverted; the caller calls the take's `release()` when done with them.
    async fn take(&self, import_id: &str, picks: &[String]) -> rt::Result<ProfileImportTake>;
}

#[async_trait(?Send)]
impl SessionProfileScanner for ProfileImportStore {
    async fn scan_git(&self, url: &str) -> rt::Result<ProfileImportScanResponse> {
        ProfileImportStore::scan_git(self, ImportTarget::Portable, url).await
    }
    async fn scan_upload(&self, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        ProfileImportStore::scan_upload(self, ImportTarget::Portable, name, file_path).await
    }
    async fn take(&self, import_id: &str, picks: &[String]) -> rt::Result<ProfileImportTake> {
        ProfileImportStore::take(self, ImportTarget::Portable, import_id, picks).await
    }
}

/// Built with [`SessionProfileImportsOptions::new`], then the optional fields by struct update.
#[derive(Clone)]
pub struct SessionProfileImportsOptions {
    pub store: Rc<SessionProfileStore>,
    pub global: Rc<dyn SessionProfileGlobalConfig>,
    pub scanner: Rc<dyn SessionProfileScanner>,
    /// `agent_profile_imports_dir(appdir)`: every temp tree goes here.
    pub work_dir: String,
    /// Defaults to the importer's `git_clone` (`https`/`ssh` only, no prompts, a deadline).
    pub clone: Option<GitCloneFn>,
    /// Default: 60 seconds.
    pub clone_timeout_ms: Option<i64>,
    /// Default: the wall clock.
    pub now: Option<Rc<dyn Fn() -> Date>>,
}
impl SessionProfileImportsOptions {
    /// The required fields; every optional one `None`.
    pub fn new(
        store: Rc<SessionProfileStore>,
        global: Rc<dyn SessionProfileGlobalConfig>,
        scanner: Rc<dyn SessionProfileScanner>,
        work_dir: impl Into<String>,
    ) -> Self {
        Self { store, global, scanner, work_dir: work_dir.into(), clone: None, clone_timeout_ms: None, now: None }
    }
}

/// A store result: the fresh profile, the items created, the notes.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredImportResult {
    pub profile: StoredSessionProfile,
    pub item_ids: Vec<String>,
    pub notes: Vec<String>,
}
impl From<ImportedStoredItems> for StoredImportResult {
    fn from(imported: ImportedStoredItems) -> Self {
        let ImportedStoredItems { profile, item_ids, notes } = imported;
        Self { profile, item_ids, notes }
    }
}

/// [`SessionProfileImports::add_plugin`]'s request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddProfilePluginInput {
    pub revision: String,
    pub agent: SessionProfileAgentId,
    pub source: SessionProfilePluginSourceRequest,
    /// Default: `fail`.
    pub on_conflict: Option<SessionProfileImportConflictPolicy>,
}
impl From<AddSessionProfilePluginRequest> for AddProfilePluginInput {
    fn from(request: AddSessionProfilePluginRequest) -> Self {
        let AddSessionProfilePluginRequest { revision, agent, source, on_conflict } = request;
        Self { revision, agent, source, on_conflict: on_conflict.map(Into::into) }
    }
}

/// [`SessionProfileImports::export_profile`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedProfile {
    pub file_name: String,
    /// The `.zip`.
    pub data: Vec<u8>,
}

/// [`SessionProfileImports::import_profile`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportedProfile {
    pub profile: StoredSessionProfile,
    pub notes: Vec<String>,
}

const CLONE_TIMEOUT_MS: i64 = 60_000;
/// Scans remembered per profile; the oldest is forgotten past this (its scan expires on its own).
const MAX_TRACKED_SCANS: usize = 64;

fn label(agent: SessionProfileAgentId) -> &'static str {
    AGENT_PROFILE_AGENT_LABELS[agent]
}

/// The kind a profile item of a Global item's kind has; `None` for a marketplace, which no profile holds.
fn profile_kind(kind: ProfileItemKind) -> Option<SessionProfileItemKind> {
    SessionProfileItemKind::from_name(kind.as_str())
}

fn meta<'a>(item: &'a ProfileItem, key: &str) -> Option<&'a str> {
    item.meta.as_ref()?.get(key).map(String::as_str)
}
/// `meta`, where TS tests it as truthy.
fn meta_text(item: &ProfileItem, key: &str) -> Option<String> {
    meta(item, key).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// `superpowers@claude-plugins-official` → `superpowers` (Claude lists plugins by id).
fn plugin_name(item: &ProfileItem) -> String {
    let bare = meta_text(item, "marketplace").and_then(|marketplace| item.name.strip_suffix(&format!("@{marketplace}")));
    bare.unwrap_or(&item.name).to_owned()
}

/// Why a Global item cannot be imported, or `None` (see [`SessionProfileGlobalItem::unavailable`]).
fn unavailable_reason(agent: SessionProfileAgentId, item: &ProfileItem) -> Option<String> {
    match item.source.r#type {
        ProfileItemSourceType::User => {}
        ProfileItemSourceType::Plugin => {
            let plugin_id = item.source.plugin_id.as_deref().unwrap_or("");
            return Some(format!("It comes with the plugin {plugin_id}: add the plugin instead.").replacen("  ", " ", 1));
        }
        ProfileItemSourceType::Inherited => {
            return Some(match item.source.owner_agent {
                Some(owner) => format!("{} owns it: import it from {}.", label(owner), label(owner)),
                None => format!("It is shared ({}).", item.source.label),
            });
        }
        ProfileItemSourceType::Bundled => return Some("It ships with the CLI.".to_owned()),
        ProfileItemSourceType::Orquester | ProfileItemSourceType::Cli => return Some("Orquester or the CLI manages it.".to_owned()),
    }
    if item.stashed == Some(true) {
        return Some("It is off in Agent config: turn it on there first.".to_owned());
    }
    if item.kind == ProfileItemKind::Plugin {
        if agent == SessionProfileAgentId::Opencode && meta(item, "source") != Some("file") {
            return Some("An npm plugin: OpenCode installs it itself, so there are no files to copy.".to_owned());
        }
        if item.path.is_none() {
            return Some("Its files cannot be found.".to_owned());
        }
        if item.warnings.iter().any(|warning| warning.code == "plugin-cache-missing") {
            return Some("Its files are not installed.".to_owned());
        }
    }
    None
}

/// The scope's agent, when it is ONE agent other than `source`.
fn scope_is_other(scope: &SessionProfileAgentScope, source: SessionProfileAgentId) -> Option<SessionProfileAgentId> {
    match scope.agents()? {
        [only] if *only != source => Some(*only),
        _ => None,
    }
}

/// The agents a converted item goes between.
#[derive(Clone, Copy)]
struct Conversion {
    from: SessionProfileAgentId,
    to: SessionProfileAgentId,
}

/// A Global plugin's files, and the temp directory to remove once they are copied.
struct GlobalPluginDir {
    dir: String,
    temp: Option<String>,
}

struct MarketplacePlugin {
    dir: String,
    version: Option<String>,
    description: Option<String>,
    commit: Option<String>,
    url: Option<String>,
    r#ref: Option<String>,
}

struct ClonedSource {
    dir: String,
    commit: Option<String>,
    url: String,
    r#ref: Option<String>,
}

/// Fills profiles, shared as the `Rc` [`new`](Self::new) answers. A method that writes spawns its work with its own `Rc`, so a scan,
/// the store mutation and the removal of its temp trees finish even when the caller drops the future.
pub struct SessionProfileImports {
    store: Rc<SessionProfileStore>,
    global: Rc<dyn SessionProfileGlobalConfig>,
    scanner: Rc<dyn SessionProfileScanner>,
    work_dir: String,
    clone: GitCloneFn,
    clone_timeout_ms: i64,
    now: Rc<dyn Fn() -> Date>,
    converter: ProfileConverter,
    /// Open scans → the profile that opened them, oldest first.
    scans: RefCell<IndexMap<String, String>>,
}
impl SessionProfileImports {
    /// `new SessionProfileImports(options)`. Does no I/O.
    pub fn new(options: SessionProfileImportsOptions) -> Rc<Self> {
        let SessionProfileImportsOptions { store, global, scanner, work_dir, clone, clone_timeout_ms, now } = options;
        let converter = create_profile_converter(ProfileConverterOptions { temp_root: work_dir.clone() });
        Rc::new(Self {
            store,
            global,
            scanner,
            work_dir,
            clone: clone.unwrap_or_else(default_git_clone),
            clone_timeout_ms: clone_timeout_ms.unwrap_or(CLONE_TIMEOUT_MS),
            now: now.unwrap_or_else(|| Rc::new(Date::now)),
            converter,
            scans: RefCell::default(),
        })
    }

    // Import from Global

    /// What `agent`'s Global setup offers the profile: each importable item, whether the profile has it, why it cannot be imported.
    pub async fn global_source(&self, profile_id: &str, agent: SessionProfileAgentId) -> rt::Result<SessionProfileGlobalSourceResponse> {
        let profile = self.store.read(profile_id).await?;
        let snapshot = self.global.snapshot(agent).await?;
        if !snapshot.installed {
            let instructions = SessionProfileGlobalInstructions { exists: false, bytes: 0 };
            return Ok(SessionProfileGlobalSourceResponse { agent, installed: false, instructions, items: Vec::new() });
        }
        let have = existing_names(&profile);
        let mut items = Vec::new();
        for item in &snapshot.items {
            if item.locked {
                continue;
            }
            let Some(kind) = profile_kind(item.kind) else { continue };
            let name = if kind == SessionProfileItemKind::Plugin { plugin_name(item) } else { item.name.clone() };
            let unavailable = unavailable_reason(agent, item);
            items.push(SessionProfileGlobalItem {
                id: item.id.clone(),
                kind,
                description: item.description.clone(),
                exists: kind != SessionProfileItemKind::Hook && have.contains(&format!("{kind}:{name}")),
                name,
                unavailable,
            });
        }
        let instructions = SessionProfileGlobalInstructions { exists: snapshot.instructions.exists, bytes: snapshot.instructions.bytes };
        Ok(SessionProfileGlobalSourceResponse { agent, installed: true, instructions, items })
    }

    /// Copies the picked Global items (and the instructions, when asked) into the profile. Global is never written.
    pub async fn import_from_global(
        self: &Rc<Self>,
        profile_id: &str,
        request: ImportSessionProfileFromGlobalRequest,
    ) -> rt::Result<StoredImportResult> {
        let (this, profile_id) = (self.clone(), profile_id.to_owned());
        rt::spawn(async move {
            let mut temps = Vec::new();
            let result = this.import_global_items(&profile_id, request, &mut temps).await;
            remove_all(&temps).await;
            result
        })
        .await
    }

    async fn import_global_items(
        &self,
        profile_id: &str,
        request: ImportSessionProfileFromGlobalRequest,
        temps: &mut Vec<String>,
    ) -> rt::Result<StoredImportResult> {
        let agent = request.agent;
        self.store.read(profile_id).await?;
        let snapshot = self.global.snapshot(agent).await?;
        if !snapshot.installed {
            return Err(profile_errors::not_installed(label(agent)).into());
        }
        let scope = request.agents.unwrap_or_default();
        let convert = scope_is_other(&scope, agent).map(|to| Conversion { from: agent, to });
        let scope = scope_record(&scope);
        let mut entries = Vec::new();
        let mut notes = Vec::new();
        for id in request.item_ids.iter().collect::<IndexSet<_>>() {
            let found = snapshot.items.iter().find(|candidate| candidate.id == *id).filter(|item| !item.locked);
            let Some((item, kind)) = found.and_then(|item| Some((item, profile_kind(item.kind)?))) else {
                let shown = str16::slice(id, 0, 120);
                return Err(errors::invalid_item(format!("{} has no item \"{shown}\" to import.", label(agent))).into());
            };
            if let Some(reason) = unavailable_reason(agent, item) {
                return Err(errors::invalid_item(format!("\"{}\" cannot be imported: {reason}", item.name)).into());
            }
            match kind {
                SessionProfileItemKind::Skill | SessionProfileItemKind::Command | SessionProfileItemKind::Mcp => {
                    let portable = self.global.export_item(agent, id).await?;
                    // An adapter exports a skill into `<work_dir>/<export dir>/<name>`: the whole export dir goes.
                    if let PortableItem::Skill { dir, .. } = &portable {
                        let parent = dirname(dir);
                        temps.push(if dirname(&parent) == self.work_dir { parent } else { dir.clone() });
                    }
                    entries.push(self.portable_entry(portable, &scope, convert, &mut notes).await?);
                }
                SessionProfileItemKind::Hook => {
                    let ProfileItemDetail::Hook { hook, .. } = self.global.read_item(agent, id).await? else {
                        return Err(errors::invalid_item(format!("\"{}\" is not a hook.", item.name)).into());
                    };
                    entries.push(SessionProfileImportEntry::Hook {
                        agent: agent.as_str().to_owned(),
                        enabled: None,
                        name: Some(str16::slice(&item.name, 0, 200).into_owned()),
                        hook,
                    });
                }
                SessionProfileItemKind::Plugin => {
                    let GlobalPluginDir { dir, temp } = self.global_plugin_dir(agent, item).await?;
                    temps.extend(temp);
                    entries.push(self.global_plugin_entry(agent, item, dir)?);
                }
            }
        }
        let instructions = match request.instructions {
            Some(mode) => {
                let text = self.global.read_instructions(agent).await?.text;
                Some(SessionProfileImportInstructions { text, mode })
            }
            None => None,
        };
        if entries.is_empty() && instructions.is_none() {
            return Err(errors::invalid("Pick at least one item to import.").into());
        }
        let on_conflict = request.on_conflict.unwrap_or(SessionProfileImportConflictPolicy::Fail);
        let options = SessionProfileImportOptions { on_conflict, instructions };
        let result = self.store.import_items(profile_id, &request.revision, entries, options).await?;
        Ok(with_notes(notes, result))
    }

    // Git / .zip / .md

    /// Clones `url` and lists its candidates; only this profile can take the scan.
    pub async fn scan_git(self: &Rc<Self>, profile_id: &str, url: &str) -> rt::Result<ProfileImportScanResponse> {
        let (this, profile_id, url) = (self.clone(), profile_id.to_owned(), url.to_owned());
        rt::spawn(async move {
            this.store.read(&profile_id).await?;
            let scan = this.scanner.scan_git(&url).await?;
            this.opened(&profile_id, scan).await
        })
        .await
    }

    /// Lists an upload's candidates. `file_path` stays the caller's (the upload route deletes it).
    pub async fn scan_upload(self: &Rc<Self>, profile_id: &str, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        let (this, profile_id) = (self.clone(), profile_id.to_owned());
        let (name, file_path) = (name.to_owned(), file_path.to_owned());
        rt::spawn(async move {
            this.store.read(&profile_id).await?;
            let scan = this.scanner.scan_upload(&name, &file_path).await?;
            this.opened(&profile_id, scan).await
        })
        .await
    }

    /// Refusals decided before an upload is read (a missing profile).
    pub async fn assert_can_scan(&self, profile_id: &str) -> rt::Result<()> {
        self.store.read(profile_id).await.map(drop)
    }

    /// Adds a scan's picks to the profile that opened it. Single-use; a stale revision is refused before the scan is spent.
    pub async fn take_scan(
        self: &Rc<Self>,
        profile_id: &str,
        import_id: &str,
        request: TakeSessionProfileImportRequest,
    ) -> rt::Result<StoredImportResult> {
        let (this, profile_id, import_id) = (self.clone(), profile_id.to_owned(), import_id.to_owned());
        rt::spawn(async move {
            if this.scans.borrow().get(&import_id) != Some(&profile_id) {
                return Err(profile_errors::import_not_found(&import_id).into());
            }
            // A take is single-use: a revision already stale must not burn the scan (the store checks again).
            let current = this.store.read(&profile_id).await?;
            if current.manifest.revision.to_string() != request.revision {
                return Err(errors::conflict().into());
            }
            let ProfileImportTake { items, notes, release } = this.scanner.take(&import_id, &request.picks).await?;
            this.scans.borrow_mut().shift_remove(&import_id);
            let result = this.import_taken_items(&profile_id, request, items).await;
            release().await;
            Ok(with_notes(notes, result?))
        })
        .await
    }

    async fn import_taken_items(
        &self,
        profile_id: &str,
        request: TakeSessionProfileImportRequest,
        items: Vec<PortableItem>,
    ) -> rt::Result<ImportedStoredItems> {
        let scope = scope_record(&request.agents.unwrap_or_default());
        let mut entries = Vec::new();
        for item in items {
            entries.push(self.portable_entry(item, &scope, None, &mut Vec::new()).await?);
        }
        let on_conflict = request.on_conflict.unwrap_or(SessionProfileImportConflictPolicy::Fail);
        self.store.import_items(profile_id, &request.revision, entries, SessionProfileImportOptions { on_conflict, instructions: None }).await
    }

    // Copy from profile

    /// Copies items of another profile with their files, plugin caches and secret values, keeping their scope and on/off state.
    pub async fn copy_from(self: &Rc<Self>, profile_id: &str, request: CopySessionProfileItemsRequest) -> rt::Result<StoredImportResult> {
        if request.from_profile_id == profile_id {
            return Err(errors::invalid("Pick another profile to copy from.").into());
        }
        let (this, profile_id) = (self.clone(), profile_id.to_owned());
        rt::spawn(async move {
            this.store.read(&profile_id).await?;
            // The source is read as ONE snapshot under its own queue (its files copied to a temp dir), released before the target's import takes
            // the target's queue: an edit of the source cannot tear the copy, and the two queues are never held together.
            let snapshot_dir = this.temp_dir("copy-").await?;
            let result = this.copy_from_snapshot(&profile_id, request, &snapshot_dir).await;
            remove_all(&[snapshot_dir]).await;
            result
        })
        .await
    }

    async fn copy_from_snapshot(
        &self,
        profile_id: &str,
        request: CopySessionProfileItemsRequest,
        snapshot_dir: &str,
    ) -> rt::Result<StoredImportResult> {
        let SessionProfileSnapshot { source, documents } =
            self.store.snapshot_source(&request.from_profile_id, &request.item_ids, snapshot_dir).await?;
        let layout = profile_layout(&source.dir);
        let mut entries = Vec::new();
        let mut notes = Vec::new();
        for item_id in request.item_ids.iter().collect::<IndexSet<_>>() {
            let found = source.items.iter().find(|entry| match entry {
                SessionProfileItemEntry::Ok { record } => record.id == *item_id,
                SessionProfileItemEntry::Unreadable { id, .. } => id.as_ref() == Some(item_id),
            });
            let Some(found) = found else { return Err(errors::item_not_found(item_id).into()) };
            let SessionProfileItemEntry::Ok { record } = found else {
                return Err(errors::invalid_item(format!("Item \"{item_id}\" of {} could not be read.", source.name)).into());
            };
            let enabled = Some(record.enabled);
            let agents = record.agents.clone();
            let single = match &record.agents {
                SessionProfileScopeRecord::All => None,
                SessionProfileScopeRecord::Agents(ids) => ids.first().cloned(),
            };
            let name = record.name.clone();
            entries.push(match &record.body {
                SessionProfileItemRecordBody::Skill => {
                    let document = documents.get(item_id).cloned().unwrap_or_default();
                    let dir = Some(layout.skill_dir(item_id));
                    SessionProfileImportEntry::Skill { name, agents, enabled, frontmatter: document.frontmatter, body: document.body, dir }
                }
                SessionProfileItemRecordBody::Command => {
                    let document = documents.get(item_id).cloned().unwrap_or_default();
                    SessionProfileImportEntry::Command { name, agents, enabled, frontmatter: document.frontmatter, body: document.body }
                }
                SessionProfileItemRecordBody::Mcp { mcp } => {
                    let secrets = source.secrets.get(item_id);
                    let mut missing = Vec::new();
                    let env = pick(mcp.env_keys.as_deref(), secrets.and_then(|secrets| secrets.env.as_ref()), &mut missing);
                    let headers = pick(mcp.header_keys.as_deref(), secrets.and_then(|secrets| secrets.headers.as_ref()), &mut missing);
                    if !missing.is_empty() {
                        let them = if missing.len() == 1 { "it" } else { "them" };
                        notes.push(format!("\"{name}\": {} had no stored value; enter {them} again.", missing.join(", ")));
                    }
                    let server = PortableMcpServer {
                        name,
                        transport: match mcp.transport {
                            SessionProfileMcpTransport::Stdio => McpTransport::Stdio,
                            SessionProfileMcpTransport::Http => McpTransport::Http,
                            SessionProfileMcpTransport::Sse => McpTransport::Sse,
                        },
                        command: mcp.command.clone(),
                        args: mcp.args.clone(),
                        cwd: mcp.cwd.clone(),
                        env: (!env.is_empty()).then_some(env),
                        url: mcp.url.clone(),
                        headers: (!headers.is_empty()).then_some(headers),
                        advanced: mcp.advanced.clone(),
                    };
                    SessionProfileImportEntry::Mcp { agents, enabled, server }
                }
                SessionProfileItemRecordBody::Hook { hook } => {
                    let Some(agent) = single else { return Err(errors::invalid_item(format!("The hook \"{name}\" names no agent.")).into()) };
                    let hook = HookDraft {
                        event: hook.event.clone(),
                        matcher: hook.matcher.clone(),
                        command: hook.command.clone(),
                        timeout_sec: hook.timeout_sec,
                    };
                    SessionProfileImportEntry::Hook { agent, enabled, name: Some(name), hook }
                }
                SessionProfileItemRecordBody::Plugin { plugin } => {
                    let Some(agent) = single else { return Err(errors::invalid_item(format!("The plugin \"{name}\" names no agent.")).into()) };
                    if source.missing_content.contains(item_id) {
                        return Err(errors::invalid_item(format!("The plugin \"{name}\" has no files in {}.", source.name)).into());
                    }
                    SessionProfileImportEntry::Plugin {
                        agent,
                        enabled,
                        plugin: SessionProfilePluginDraft {
                            name,
                            marketplace: plugin.marketplace.clone(),
                            version: plugin.version.clone(),
                            description: record.description.clone(),
                        },
                        source: read_session_profile_plugin_source(plugin.source.as_ref()),
                        dir: layout.plugin_cache_dir(item_id),
                    }
                }
            });
        }
        let instructions = request.instructions.map(|mode| SessionProfileImportInstructions { text: source.instructions.clone(), mode });
        if entries.is_empty() && instructions.is_none() {
            return Err(errors::invalid("Pick at least one item to copy.").into());
        }
        let on_conflict = request.on_conflict.unwrap_or(SessionProfileImportConflictPolicy::Fail);
        let options = SessionProfileImportOptions { on_conflict, instructions };
        let result = self.store.import_items(profile_id, &request.revision, entries, options).await?;
        Ok(with_notes(notes, result))
    }

    // Plugins

    /// Adds a marketplace plugin, or an installed Global one, to the profile's own plugin cache.
    pub async fn add_plugin(self: &Rc<Self>, profile_id: &str, request: AddProfilePluginInput) -> rt::Result<StoredImportResult> {
        let (this, profile_id) = (self.clone(), profile_id.to_owned());
        rt::spawn(async move {
            this.store.read(&profile_id).await?;
            let mut temps = Vec::new();
            let result = this.import_plugin(&profile_id, request, &mut temps).await;
            remove_all(&temps).await;
            result
        })
        .await
    }

    async fn import_plugin(&self, profile_id: &str, request: AddProfilePluginInput, temps: &mut Vec<String>) -> rt::Result<StoredImportResult> {
        let agent = request.agent;
        let entry = match request.source {
            SessionProfilePluginSourceRequest::Global { item_id } => {
                let snapshot = self.global.snapshot(agent).await?;
                if !snapshot.installed {
                    return Err(profile_errors::not_installed(label(agent)).into());
                }
                let found = snapshot.items.iter().find(|candidate| candidate.id == item_id && candidate.kind == ProfileItemKind::Plugin);
                let Some(item) = found else {
                    let shown = str16::slice(&item_id, 0, 120);
                    return Err(errors::invalid_item(format!("{} has no plugin \"{shown}\".", label(agent))).into());
                };
                if let Some(reason) = unavailable_reason(agent, item) {
                    return Err(errors::invalid_item(format!("\"{}\" cannot be added: {reason}", item.name)).into());
                }
                let GlobalPluginDir { dir, temp } = self.global_plugin_dir(agent, item).await?;
                temps.extend(temp);
                self.global_plugin_entry(agent, item, dir)?
            }
            SessionProfilePluginSourceRequest::Marketplace { marketplace, plugin } => {
                if agent == SessionProfileAgentId::Opencode {
                    return Err(errors::invalid_item("OpenCode has no marketplaces: add one of its plugin files from Global.").into());
                }
                let fetched = self.marketplace_plugin(agent, &marketplace, &plugin, temps).await?;
                let source = SessionProfilePluginSourceRecord {
                    r#type: SessionProfilePluginSourceType::Marketplace,
                    marketplace: Some(marketplace.clone()),
                    commit: fetched.commit,
                    url: fetched.url,
                    r#ref: fetched.r#ref,
                    copied_at: (self.now)().to_iso_string()?,
                    extra: Map::new(),
                };
                SessionProfileImportEntry::Plugin {
                    agent: agent.as_str().to_owned(),
                    enabled: None,
                    plugin: SessionProfilePluginDraft {
                        name: plugin,
                        marketplace: Some(marketplace),
                        version: fetched.version,
                        description: fetched.description,
                    },
                    source: Some(source),
                    dir: fetched.dir,
                }
            }
        };
        let on_conflict = request.on_conflict.unwrap_or(SessionProfileImportConflictPolicy::Fail);
        let options = SessionProfileImportOptions { on_conflict, instructions: None };
        Ok(self.store.import_items(profile_id, &request.revision, vec![entry], options).await?.into())
    }

    // Export / import a whole profile

    /// The profile as a portable `.zip`, without secret values.
    pub async fn export_profile(&self, profile_id: &str) -> rt::Result<ExportedProfile> {
        let content = self.store.read_export(profile_id).await?;
        Ok(ExportedProfile { file_name: export_file_name(&content.name), data: build_profile_export(&content, (self.now)())? })
    }

    /// A new profile from an export `.zip`. `file_path` stays the caller's (the upload route deletes it).
    pub async fn import_profile(self: &Rc<Self>, name: &str, file_path: &str) -> rt::Result<ImportedProfile> {
        if !rt::re!(r"\.zip$", "i").test(name) {
            return Err(profile_errors::import_failed("Upload an Agent Profile export (.zip).").into());
        }
        let (this, file_path) = (self.clone(), file_path.to_owned());
        rt::spawn(async move {
            let read = read_profile_export(&file_path, &this.work_dir).await?;
            let profile = this.store.create_from_export(&read.dir, &read.manifest).await;
            read.dispose().await;
            Ok(ImportedProfile { profile: profile?, notes: read.notes })
        })
        .await
    }

    // Internals

    async fn opened(&self, profile_id: &str, scan: ProfileImportScanResponse) -> rt::Result<ProfileImportScanResponse> {
        {
            let mut scans = self.scans.borrow_mut();
            scans.insert(scan.import_id.clone(), profile_id.to_owned());
            while scans.len() > MAX_TRACKED_SCANS {
                scans.shift_remove_index(0);
            }
        }
        let have = existing_names(&self.store.read(profile_id).await?);
        let mut scan = scan;
        for candidate in &mut scan.candidates {
            candidate.exists = have.contains(&format!("{}:{}", candidate.kind, candidate.name));
        }
        Ok(scan)
    }

    /// A skill, command or MCP server lifted out of an agent or a scan as the profile stores it: scope `scope`; `convert` set when that scope
    /// is one agent other than the source (frontmatter mapped, MCP settings converted, their notes added).
    async fn portable_entry(
        &self,
        item: PortableItem,
        scope: &SessionProfileScopeRecord,
        convert: Option<Conversion>,
        notes: &mut Vec<String>,
    ) -> rt::Result<SessionProfileImportEntry> {
        let agents = scope.clone();
        let mapped = |name: &str, frontmatter: Frontmatter, kind: ProfileDocumentKind, notes: &mut Vec<String>| {
            let Some(Conversion { to, .. }) = convert else { return frontmatter };
            let mapped = map_frontmatter(&frontmatter, kind, to);
            notes.extend(dropped_keys_note(&mapped.dropped, to).iter().map(|note| format!("{name}: {note}")));
            mapped.frontmatter
        };
        match item {
            PortableItem::Skill { name, dir } => {
                let Ok(text) = fs::read_file_to_string(&join(&[&dir, PROFILE_SKILL_FILE])).await else {
                    return Err(errors::invalid_item(format!("The skill \"{name}\" has no readable {PROFILE_SKILL_FILE}.")).into());
                };
                let document = parse_markdown_document(&text, FrontmatterYamlOptions::default())?;
                let frontmatter = mapped(&name, document.frontmatter, ProfileDocumentKind::Skill, notes);
                Ok(SessionProfileImportEntry::Skill { name, agents, enabled: None, frontmatter, body: document.body, dir: Some(dir) })
            }
            PortableItem::Command { name, frontmatter, body } => {
                let frontmatter = mapped(&name, frontmatter, ProfileDocumentKind::Command, notes);
                Ok(SessionProfileImportEntry::Command { name, agents, enabled: None, frontmatter, body })
            }
            PortableItem::Mcp { server } => {
                let Some(Conversion { from, to }) = convert else {
                    return Ok(SessionProfileImportEntry::Mcp { agents, enabled: None, server });
                };
                let name = server.name.clone();
                let converted = (self.converter)(&PortableItem::Mcp { server }, from, to)?;
                notes.extend(converted.notes.iter().map(|note| format!("{name}: {note}")));
                let PortableItem::Mcp { server } = converted.item else {
                    return Err(errors::invalid_item(format!("\"{name}\" could not be converted.")).into());
                };
                Ok(SessionProfileImportEntry::Mcp { agents, enabled: None, server })
            }
        }
    }

    /// The entry of an installed Global plugin whose files are in `dir`.
    fn global_plugin_entry(&self, agent: SessionProfileAgentId, item: &ProfileItem, dir: String) -> rt::Result<SessionProfileImportEntry> {
        let marketplace = meta_text(item, "marketplace");
        let source = SessionProfilePluginSourceRecord {
            r#type: SessionProfilePluginSourceType::Global,
            marketplace: marketplace.clone(),
            commit: None,
            url: None,
            r#ref: None,
            copied_at: (self.now)().to_iso_string()?,
            extra: Map::new(),
        };
        Ok(SessionProfileImportEntry::Plugin {
            agent: agent.as_str().to_owned(),
            enabled: None,
            plugin: SessionProfilePluginDraft {
                name: plugin_name(item),
                marketplace,
                version: meta_text(item, "version"),
                description: item.description.as_deref().map(|text| str16::slice(text, 0, 2000).into_owned()),
            },
            source: Some(source),
            dir,
        })
    }

    /// An installed Global plugin's files: its root directory (Codex: the version directory of its cache), or, for an OpenCode plugin file, a
    /// temp directory holding a copy of that one file.
    async fn global_plugin_dir(&self, agent: SessionProfileAgentId, item: &ProfileItem) -> rt::Result<GlobalPluginDir> {
        self.read_global_plugin_dir(agent, item).await.map_err(|error| {
            if error.is::<AgentProfileError>() {
                return error;
            }
            errors::invalid_item(format!("The plugin \"{}\"'s files cannot be read ({}).", item.name, error.message())).into()
        })
    }

    async fn read_global_plugin_dir(&self, agent: SessionProfileAgentId, item: &ProfileItem) -> rt::Result<GlobalPluginDir> {
        // `unavailable_reason` refused a plugin without one.
        let path = item.path.as_deref().unwrap_or_default();
        if agent == SessionProfileAgentId::Opencode {
            let real = fs::realpath(path).await?;
            if !fs::lstat(&real).await?.is_file() {
                return Err(Error::new("it is not a file"));
            }
            let temp = self.temp_dir("plugin-file-").await?;
            let dir = join(&[&temp, "plugin"]);
            fs::mkdir(&dir, MkdirOptions::new().mode(0o700)).await?;
            fs::copy_file(&real, &join(&[&dir, &basename(path)]), 0).await?;
            return Ok(GlobalPluginDir { dir, temp: Some(temp) });
        }
        let dir = if agent == SessionProfileAgentId::Codex {
            installed_plugin_root(path, meta(item, "version")).await?
        } else {
            fs::realpath(path).await?
        };
        if !fs::lstat(&dir).await?.is_directory() {
            return Err(Error::new("it is not a folder"));
        }
        Ok(GlobalPluginDir { dir, temp: None })
    }

    /// A marketplace plugin's files: in the marketplace's checkout, or cloned (see the module header).
    async fn marketplace_plugin(
        &self,
        agent: SessionProfileAgentId,
        marketplace: &str,
        plugin: &str,
        temps: &mut Vec<String>,
    ) -> rt::Result<MarketplacePlugin> {
        let location = self.global.plugin_source(agent, marketplace, plugin).await?;
        let (mut dir, commit, url, r#ref) = match location.source {
            PluginSource::Local { dir } => {
                let commit = match &location.marketplace_dir {
                    Some(marketplace_dir) => read_git_commit(marketplace_dir).await,
                    None => None,
                };
                if !fs::lstat(&dir).await.is_ok_and(|st| st.is_directory()) {
                    return Err(profile_errors::import_failed(format!("The marketplace \"{marketplace}\" has no folder for \"{plugin}\".")).into());
                }
                (dir, commit, None, None)
            }
            PluginSource::Remote { description, fetch } => {
                let Some(fetch) = fetch else {
                    let message = format!("Orquester cannot fetch \"{plugin}\" ({description}). Install it in Agent config, then add it from Global.");
                    return Err(profile_errors::import_failed(message).into());
                };
                let cloned = self.clone_source(fetch, temps).await?;
                (cloned.dir, cloned.commit, Some(cloned.url), cloned.r#ref)
            }
        };
        let manifest = read_plugin_manifest(&dir).await;
        let version =
            location.version.or(manifest.version).or_else(|| commit.as_deref().map(|commit| str16::slice(commit, 0, 12).into_owned()));
        // Claude loads a plugin directory by its manifest: a catalogue-only (`strict: false`) plugin gets one.
        if agent == SessionProfileAgentId::Claude && !manifest.claude {
            let temp = self.temp_dir("plugin-").await?;
            temps.push(temp.clone());
            let staged = join(&[&temp, "plugin"]);
            measure_tree(&dir, PLUGIN_TREE_CAPS, &format!("The plugin \"{plugin}\"")).await?;
            copy_tree(&dir, &staged, CopyTreeOptions { refuse_symlinks: true }).await?;
            fs::mkdir(&join(&[&staged, ".claude-plugin"]), MkdirOptions::RECURSIVE.mode(0o700)).await?;
            let mut document = Map::new();
            document.insert("name".to_owned(), plugin.into());
            if let Some(version) = &version {
                document.insert("version".to_owned(), version.as_str().into());
            }
            let text = format!("{}\n", json::stringify_pretty(&document, 2));
            fs::write_file_with(&join(&[&staged, ".claude-plugin", "plugin.json"]), text, WriteFileOptions::new().mode(0o600)).await?;
            dir = staged;
        }
        Ok(MarketplacePlugin { dir, version, description: manifest.description, commit, url, r#ref })
    }

    /// Clones a remote plugin source (the importer's URL rules and clone) into a temp dir; the plugin's folder inside it.
    async fn clone_source(&self, fetch: PluginFetchSource, temps: &mut Vec<String>) -> rt::Result<ClonedSource> {
        let parsed = parse_git_import_url(&fetch.url)?;
        let r#ref = fetch.ref_.or(parsed.r#ref);
        if let Some(name) = &r#ref
            && (!rt::re!(r"^[A-Za-z0-9._][A-Za-z0-9._/-]{0,249}$").test(name) || name.contains(".."))
        {
            let shown = str16::slice(name, 0, 80);
            return Err(profile_errors::import_failed(format!("\"{shown}\" is not a branch or tag name that can be cloned.")).into());
        }
        let clone_url = parsed.clone_url;
        let temp = self.temp_dir("plugin-clone-").await?;
        temps.push(temp.clone());
        let tree = join(&[&temp, "tree"]);
        let options = GitCloneOptions { timeout_ms: self.clone_timeout_ms, ..GitCloneOptions::default() };
        if let Err(error) = (self.clone)(clone_url.clone(), r#ref.clone(), tree.clone(), options).await {
            if error.is::<AgentProfileError>() {
                return Err(error);
            }
            let detail = str16::slice(error.message(), 0, 500);
            return Err(profile_errors::import_failed(format!("Could not clone {clone_url}: {detail}")).into());
        }
        let commit = read_git_commit(&tree).await;
        fs::rm(&join(&[&tree, ".git"]), RmOptions::RECURSIVE_FORCE).await?;
        let parts: Vec<String> = [parsed.sub_path, fetch.path].into_iter().flatten().collect();
        let mut dir = sub_folder(&tree, &parts.join("/")).await?;
        if let Some(catalog_plugin) = &fetch.catalog_plugin {
            for catalog in [".claude-plugin/marketplace.json", ".grok-plugin/marketplace.json"] {
                if fs::lstat(&join(&[&dir, catalog])).await.is_ok_and(|st| st.is_symbolic_link()) {
                    return Err(profile_errors::import_failed(format!("The marketplace's {catalog} is a symlink.")).into());
                }
            }
            let inner = catalog_plugin_source(&dir, catalog_plugin).await.map_err(|error| {
                let message = format!("The marketplace at {clone_url} does not list \"{catalog_plugin}\" ({}).", error.message());
                Error::from(profile_errors::import_failed(message))
            })?;
            let inner = match inner.source {
                PluginSource::Local { dir } => dir,
                PluginSource::Remote { description, .. } => {
                    let message = format!("\"{catalog_plugin}\" lives outside its marketplace ({description}); Orquester fetches one level only.");
                    return Err(profile_errors::import_failed(message).into());
                }
            };
            dir = sub_folder(&tree, &str16::slice_from(&inner, str16::len(&tree) as i64 + 1)).await?;
        }
        Ok(ClonedSource { dir, commit, url: clone_url, r#ref })
    }

    async fn temp_dir(&self, prefix: &str) -> rt::Result<String> {
        fs::mkdir(&self.work_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        fs::mkdtemp(&join(&[&self.work_dir, &format!("session-profile-{prefix}")])).await
    }
}

/// `{ ...result, notes: [...notes, ...result.notes] }`.
fn with_notes(mut notes: Vec<String>, result: ImportedStoredItems) -> StoredImportResult {
    let ImportedStoredItems { profile, item_ids, notes: stored } = result;
    notes.extend(stored);
    StoredImportResult { profile, item_ids, notes }
}

/// The stored values of `keys`, in the order a JS object has them; a key without one goes to `missing`.
fn pick(keys: Option<&[String]>, values: Option<&IndexMap<String, String>>, missing: &mut Vec<String>) -> IndexMap<String, String> {
    let mut out = Map::new();
    for key in keys.unwrap_or_default() {
        match values.and_then(|values| values.get(key)) {
            Some(value) => {
                out.insert(key.clone(), value.as_str().into());
            }
            None => missing.push(key.clone()),
        }
    }
    json::order_keys(&mut out);
    out.into_iter().filter_map(|(key, value)| Some((key, value.as_str()?.to_owned()))).collect()
}

/// `"<kind>:<name>"` of the profile's readable items.
fn existing_names(profile: &StoredSessionProfile) -> IndexSet<String> {
    profile.items.iter().filter_map(SessionProfileItemEntry::record).map(|record| format!("{}:{}", record.kind(), record.name)).collect()
}

/// `root/<rel>`, refusing `..`, a missing folder, and one reached through a symlink. `""` is the root.
async fn sub_folder(root: &str, rel: &str) -> rt::Result<String> {
    let mut current = root.to_owned();
    for segment in rel.split('/').filter(|part| !part.is_empty() && *part != ".") {
        if segment == ".." || segment.contains('\0') {
            return Err(profile_errors::import_failed("The plugin's folder is not a plain path inside the repository.").into());
        }
        current = join(&[&current, segment]);
        let st = fs::lstat(&current).await.ok();
        if st.as_ref().is_some_and(|st| st.is_symbolic_link()) {
            return Err(profile_errors::import_failed(format!("\"{rel}\" goes through a symlink.")).into());
        }
        if !st.is_some_and(|st| st.is_directory()) {
            return Err(profile_errors::import_failed(format!("The repository has no folder \"{rel}\".")).into());
        }
    }
    Ok(current)
}

#[derive(Default)]
struct PluginManifest {
    /// It is Claude's own (`.claude-plugin/plugin.json`).
    claude: bool,
    version: Option<String>,
    description: Option<String>,
}

/// The plugin manifest's version and description (`.claude-plugin`, `.codex-plugin`, `.grok-plugin`, `plugin.json`), if any.
async fn read_plugin_manifest(dir: &str) -> PluginManifest {
    for rel in [".claude-plugin/plugin.json", ".codex-plugin/plugin.json", ".grok-plugin/plugin.json", "plugin.json"] {
        let path = join(&[dir, rel]);
        // A symlink is never read (`lstat`: it is not a file).
        if !fs::lstat(&path).await.is_ok_and(|st| st.is_file() && st.size <= 1024 * 1024) {
            continue;
        }
        let Ok(text) = fs::read_file_to_string(&path).await else { continue };
        // `null` has no properties: TS throws on it and tries the next file.
        let doc = match json::parse(&text) {
            Err(_) | Ok(Value::Null) => continue,
            Ok(doc) => doc,
        };
        let field = |key: &str| doc.get(key).and_then(Value::as_str);
        return PluginManifest {
            claude: rel.starts_with(".claude-plugin"),
            version: field("version").filter(|version| str16::len(version) <= 100).map(str::to_owned),
            description: field("description").map(|text| str16::slice(text, 0, 2000).into_owned()),
        };
    }
    PluginManifest::default()
}

async fn remove_all(paths: &[String]) {
    for path in paths {
        let _ = fs::rm(path, RmOptions::RECURSIVE_FORCE).await;
    }
}

#[cfg(test)]
#[path = "imports_test.rs"]
mod imports_test;
