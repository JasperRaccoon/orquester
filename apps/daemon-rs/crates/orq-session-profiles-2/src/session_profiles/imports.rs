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
//! Every temp directory lives under `work_dir` (Agent config's imports dir, whose import store sweeps leftovers) and is removed here once the
//! store has copied it.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_profile_1::agent_profile::convert::{ProfileConverter, ProfileConverterOptions, create_profile_converter};
use orq_agent_profile_1::agent_profile::import::{ImportTarget, ProfileImportStore, ProfileImportTake};
use orq_agent_profile_import_1::agent_profile::import::git_clone::{GitCloneFn, default_git_clone};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{PluginSourceLocation, PortableItem};
use orq_api_5::api_pkg::{
    AddSessionProfilePluginRequest, AgentProfileSnapshot, CopySessionProfileItemsRequest, ImportSessionProfileFromGlobalRequest,
    ProfileImportScanResponse, ProfileInstructionsResponse, ProfileItemDetail, SessionProfileAgentId, SessionProfileGlobalSourceResponse,
    SessionProfileImportConflictPolicy, SessionProfilePluginSourceRequest, TakeSessionProfileImportRequest,
};
use orq_session_profiles_1::session_profiles::store::{ImportedStoredItems, SessionProfileStore, StoredSessionProfile};
use rt::date::Date;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// What Import from Global and the plugin flow read of an agent's Global setup. The daemon passes its `AgentProfileService`
/// (`agent_profile/service.rs`, whose methods of these names it is; the impl belongs in
/// orq-agent-profile-2, which this crate does not reach); tests put a fake here.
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

/// Fills profiles, shared as the `Rc` [`new`](Self::new) answers. A method that writes spawns its work with its own `Rc`, so the store
/// mutation and the removal of its temp trees finish even when the caller drops the future.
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
    this: Weak<Self>,
}
impl SessionProfileImports {
    /// `new SessionProfileImports(options)`. Does no I/O.
    pub fn new(options: SessionProfileImportsOptions) -> Rc<Self> {
        let SessionProfileImportsOptions { store, global, scanner, work_dir, clone, clone_timeout_ms, now } = options;
        let converter = create_profile_converter(ProfileConverterOptions { temp_root: work_dir.clone() });
        Rc::new_cyclic(|this| Self {
            store,
            global,
            scanner,
            work_dir,
            clone: clone.unwrap_or_else(default_git_clone),
            clone_timeout_ms: clone_timeout_ms.unwrap_or(CLONE_TIMEOUT_MS),
            now: now.unwrap_or_else(|| Rc::new(Date::now)),
            converter,
            scans: RefCell::default(),
            this: this.clone(),
        })
    }

    // Import from Global

    /// What `agent`'s Global setup offers the profile: each importable item, whether the profile has it, why it cannot be imported.
    pub async fn global_source(&self, profile_id: &str, agent: SessionProfileAgentId) -> rt::Result<SessionProfileGlobalSourceResponse> {
        todo!()
    }

    /// Copies the picked Global items (and the instructions, when asked) into the profile. Global is never written.
    pub async fn import_from_global(&self, profile_id: &str, request: ImportSessionProfileFromGlobalRequest) -> rt::Result<StoredImportResult> {
        todo!()
    }

    // Git / .zip / .md

    /// Clones `url` and lists its candidates; only this profile can take the scan.
    pub async fn scan_git(&self, profile_id: &str, url: &str) -> rt::Result<ProfileImportScanResponse> {
        todo!()
    }

    /// Lists an upload's candidates. `file_path` stays the caller's (the upload route deletes it).
    pub async fn scan_upload(&self, profile_id: &str, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        todo!()
    }

    /// Refusals decided before an upload is read (a missing profile).
    pub async fn assert_can_scan(&self, profile_id: &str) -> rt::Result<()> {
        todo!()
    }

    /// Adds a scan's picks to the profile that opened it. Single-use; a stale revision is refused before the scan is spent.
    pub async fn take_scan(&self, profile_id: &str, import_id: &str, request: TakeSessionProfileImportRequest) -> rt::Result<StoredImportResult> {
        todo!()
    }

    // Copy from profile

    /// Copies items of another profile with their files, plugin caches and secret values, keeping their scope and on/off state.
    pub async fn copy_from(&self, profile_id: &str, request: CopySessionProfileItemsRequest) -> rt::Result<StoredImportResult> {
        todo!()
    }

    // Plugins

    /// Adds a marketplace plugin, or an installed Global one, to the profile's own plugin cache.
    pub async fn add_plugin(&self, profile_id: &str, request: AddProfilePluginInput) -> rt::Result<StoredImportResult> {
        todo!()
    }

    // Export / import a whole profile

    /// The profile as a portable `.zip`, without secret values.
    pub async fn export_profile(&self, profile_id: &str) -> rt::Result<ExportedProfile> {
        todo!()
    }

    /// A new profile from an export `.zip`. `file_path` stays the caller's (the upload route deletes it).
    pub async fn import_profile(&self, name: &str, file_path: &str) -> rt::Result<ImportedProfile> {
        todo!()
    }
}
