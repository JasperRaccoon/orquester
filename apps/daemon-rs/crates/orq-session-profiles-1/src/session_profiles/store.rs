//! Port of apps/daemon/src/session-profiles/store.ts
//!
//! Agent Profiles, the on-disk profile store (spec §4.4). Every profile is one directory under `session_profile_sources_dir(appdir)` laid out
//! as `layout.rs` describes; this is the ONLY writer.
//!
//! - Concurrency: one optimistic `revision` per profile (the manifest's counter, a decimal string on the wire). Every mutation names the
//!   revision it was based on and bumps it; a stale one is 409 `PROFILE_CONFLICT`. Mutations of one profile run one at a time (a per-profile
//!   queue held HERE, so every writer is serialized); creating, renaming and duplicating also hold a catalog-wide slot so profile names stay
//!   unique.
//! - Writes are atomic (`agent_profile/infra/fs_write.rs`: temp file, fsync, rename). An item mutation writes the item's content first, its
//!   secrets next, and the manifest LAST: the manifest write is the commit; a failure before it removes a new item's files again. A new or
//!   duplicated profile is built in a hidden temp directory and renamed into place; a deleted one is renamed away before it is removed.
//! - Secrets: MCP env/header VALUES live only in `secrets.json` (0600, in a 0700 directory) and are never returned by anything here except
//!   [`SessionProfileStore::read_source`] and [`SessionProfileStore::snapshot_source`], whose results are for preparers and copies only. Error
//!   messages never quote a value.
//! - Tolerance: an item that does not read is reported and kept verbatim (it can still be deleted); a profile whose manifest does not read is
//!   listed as an error and never rewritten.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_infra_1::agent_profile::adapters::types::PortableMcpServer;
use orq_agent_profile_infra_1::agent_profile::infra::frontmatter::Frontmatter;
use orq_api_5::api_pkg::{
    CreateSessionProfileRequest, HookDraft, SessionProfileAgentScope, SessionProfileImportConflictPolicy, SessionProfileInstructionsMode,
    SessionProfileInstructionsResponse, SessionProfileItemDraft, SessionProfileItemKind, SessionProfileListError, SessionProfilePluginDraft,
    SessionProfilePluginSource, SessionProfileSettingsDraft, UpdateSessionProfileRequest,
};
use orq_config_3::config_pkg::{
    SessionProfileItemEntry, SessionProfileItemRecord, SessionProfileManifestFile, SessionProfileManifestRecord, SessionProfileScopeRecord,
    SessionProfileSettingsRecord, session_profile_sources_dir,
};
use orq_root_3::session_profiles::files::ZipEntry;
use orq_root_3::session_profiles::resolve::SessionProfileSource;
use rt::Promise;
use rt::crypto::random_uuid;
use rt::date::Date;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

/// A profile as read from disk, no secret values.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredSessionProfile {
    pub dir: String,
    pub manifest: SessionProfileManifestRecord,
    pub items: Vec<SessionProfileItemEntry>,
    pub has_instructions: bool,
    /// Plugin items whose cache directory holds files.
    pub cached_plugins: IndexSet<String>,
}

/// A skill's or command's file, read: `{ frontmatter, body }`. For the wire, `frontmatter_to_json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StoredSessionProfileDocument {
    pub frontmatter: Frontmatter,
    pub body: String,
}

/// One item with its content: a skill's or command's document, a skill's other files.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredSessionProfileItem {
    pub record: SessionProfileItemRecord,
    pub document: Option<StoredSessionProfileDocument>,
    pub files: Option<Vec<String>>,
    /// A plugin's cache holds files.
    pub cached: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CreateStoredProfileInput {
    pub name: String,
    pub icon: Option<String>,
    pub description: Option<String>,
    pub settings: Option<SessionProfileSettingsDraft>,
}
impl From<CreateSessionProfileRequest> for CreateStoredProfileInput {
    fn from(request: CreateSessionProfileRequest) -> Self {
        let CreateSessionProfileRequest { name, icon, description, settings } = request;
        Self { name, icon, description, settings }
    }
}

/// A profile Orquester owns ([`SessionProfileStore::ensure_managed`]): a fixed id, no items, its own settings record and instructions. Kept
/// out of user-facing lists and edits (`manifest.managed`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ManagedProfileSpec {
    pub id: String,
    /// What owns it, e.g. `"knowledge-indexer"` (`manifest.managed`).
    pub managed: String,
    pub name: String,
    pub description: String,
    /// The raw settings record written as is (it may carry daemon-internal keys).
    pub settings: SessionProfileSettingsRecord,
    pub instructions: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateStoredProfileInput {
    pub name: Option<String>,
    /// `Some(None)` (or `""`) clears it.
    pub icon: Option<Option<String>>,
    pub description: Option<String>,
    pub settings: Option<SessionProfileSettingsDraft>,
}
impl From<UpdateSessionProfileRequest> for UpdateStoredProfileInput {
    /// The request without its `revision`.
    fn from(request: UpdateSessionProfileRequest) -> Self {
        let UpdateSessionProfileRequest { revision: _, name, icon, description, settings } = request;
        Self { name, icon, description, settings }
    }
}

/// One item an import, a copy or the plugin flow adds ([`SessionProfileStore::import_items`]). Daemon-internal: an MCP server carries REAL
/// secret values, never serialize, log or return one.
///
/// Scopes are the stored kind (a copied item's may name an agent this build does not know: the store refuses it); [`scope_record`] makes one
/// from a wire scope.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionProfileImportEntry {
    Skill {
        name: String,
        agents: SessionProfileScopeRecord,
        enabled: Option<bool>,
        /// `SKILL.md`'s frontmatter and body as the profile will store them (`name` is set to the item's).
        frontmatter: Frontmatter,
        body: String,
        /// The skill's directory: its other files are copied too (no symlinks, capped).
        dir: Option<String>,
    },
    Command {
        name: String,
        agents: SessionProfileScopeRecord,
        enabled: Option<bool>,
        frontmatter: Frontmatter,
        body: String,
    },
    Mcp {
        agents: SessionProfileScopeRecord,
        enabled: Option<bool>,
        server: PortableMcpServer,
    },
    Hook {
        /// An agent id (`SessionProfileAgentId::as_str`).
        agent: String,
        enabled: Option<bool>,
        name: Option<String>,
        hook: HookDraft,
    },
    Plugin {
        /// An agent id (`SessionProfileAgentId::as_str`).
        agent: String,
        enabled: Option<bool>,
        plugin: SessionProfilePluginDraft,
        /// TS `plugin.source`.
        source: Option<SessionProfilePluginSource>,
        /// The plugin's root directory (or, OpenCode, a directory holding its file): copied whole into the plugin cache.
        dir: String,
    },
}
impl SessionProfileImportEntry {
    /// `entry.kind`.
    pub fn kind(&self) -> SessionProfileItemKind {
        match self {
            Self::Skill { .. } => SessionProfileItemKind::Skill,
            Self::Command { .. } => SessionProfileItemKind::Command,
            Self::Mcp { .. } => SessionProfileItemKind::Mcp,
            Self::Hook { .. } => SessionProfileItemKind::Hook,
            Self::Plugin { .. } => SessionProfileItemKind::Plugin,
        }
    }
}

/// A wire scope as the manifest stores it.
pub fn scope_record(scope: &SessionProfileAgentScope) -> SessionProfileScopeRecord {
    match scope.agents() {
        None => SessionProfileScopeRecord::All,
        Some(agents) => SessionProfileScopeRecord::Agents(agents.iter().map(|agent| agent.as_str().to_owned()).collect()),
    }
}

/// Instructions brought in with imported items (`""` text with `replace` removes them).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionProfileImportInstructions {
    pub text: String,
    pub mode: SessionProfileInstructionsMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionProfileImportOptions {
    pub on_conflict: SessionProfileImportConflictPolicy,
    pub instructions: Option<SessionProfileImportInstructions>,
}

/// A profile's portable copy ([`SessionProfileStore::read_export`]): its manifest (no secret values anywhere) and its files.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionProfileExportContent {
    pub name: String,
    pub manifest: SessionProfileManifestFile,
    pub files: Vec<ZipEntry>,
}

#[derive(Clone, Default)]
pub struct SessionProfileStoreOptions {
    pub appdir: String,
    /// Default: the wall clock.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// Mints profile and item ids (tests pin them). Must answer path-safe, unique ids. Default: a random UUID.
    pub new_id: Option<Rc<dyn Fn() -> String>>,
}

/// [`SessionProfileReader::list`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StoredSessionProfileList {
    pub profiles: Vec<StoredSessionProfile>,
    pub errors: Vec<SessionProfileListError>,
}

/// [`SessionProfileStore::snapshot_source`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionProfileSnapshot {
    /// Its `dir` is the snapshot's directory. WITH secret values.
    pub source: SessionProfileSource,
    /// The chosen skills' and commands' documents, by item id.
    pub documents: IndexMap<String, StoredSessionProfileDocument>,
}

/// [`SessionProfileStore::ensure_managed`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct EnsuredManagedProfile {
    pub profile: StoredSessionProfile,
    pub changed: bool,
}

/// [`SessionProfileStore::create_item`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct CreatedStoredItem {
    pub profile: StoredSessionProfile,
    pub item_id: String,
}

/// [`SessionProfileStore::import_items`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportedStoredItems {
    pub profile: StoredSessionProfile,
    pub item_ids: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Default)]
pub struct DeleteStoredProfileOptions {
    /// Runs in the delete's own step, after the revision check; an error deletes nothing.
    pub precondition: Option<Box<dyn FnOnce() -> rt::Result<()>>>,
}

/// The reads a consumer that only looks at profiles takes (TS `Pick<SessionProfileStore, "list" | "read">`): tests put a fake here.
#[async_trait(?Send)]
pub trait SessionProfileReader {
    /// Every profile; one that cannot be read is an error entry, never a failed list.
    async fn list(&self) -> rt::Result<StoredSessionProfileList>;
    /// One profile. 404 `PROFILE_NOT_FOUND`; 500 `PROFILE_UNREADABLE` when its manifest does not read.
    async fn read(&self, profile_id: &str) -> rt::Result<StoredSessionProfile>;
}

/// Runs tasks one at a time per key: each key's last task, settled once it is done.
#[derive(Default)]
struct KeyedQueue {
    tails: RefCell<HashMap<String, Promise<()>>>,
}

/// The profile store, shared as the `Rc` [`new`](Self::new) answers. A queued method's work is spawned with its own `Rc` of the store, so it
/// finishes even when the caller drops the future.
pub struct SessionProfileStore {
    appdir: String,
    now: Rc<dyn Fn() -> Date>,
    new_id: Rc<dyn Fn() -> String>,
    queue: Rc<KeyedQueue>,
    this: Weak<Self>,
}
impl SessionProfileStore {
    /// `new SessionProfileStore(options)`. Does no I/O.
    pub fn new(options: SessionProfileStoreOptions) -> Rc<Self> {
        let SessionProfileStoreOptions { appdir, now, new_id } = options;
        Rc::new_cyclic(|this| Self {
            appdir,
            now: now.unwrap_or_else(|| Rc::new(Date::now)),
            new_id: new_id.unwrap_or_else(|| Rc::new(random_uuid)),
            queue: Rc::default(),
            this: this.clone(),
        })
    }

    /// The directory every profile lives in.
    pub fn root(&self) -> String {
        session_profile_sources_dir(&self.appdir)
    }

    /// Creates the root (0700) and removes what an interrupted create, duplicate or delete left behind.
    pub async fn init(&self) -> rt::Result<()> {
        todo!()
    }

    // Reads

    /// See [`SessionProfileReader::list`].
    pub async fn list(&self) -> rt::Result<StoredSessionProfileList> {
        todo!()
    }

    /// See [`SessionProfileReader::read`].
    pub async fn read(&self, profile_id: &str) -> rt::Result<StoredSessionProfile> {
        todo!()
    }

    /// One item with its content.
    pub async fn read_item(&self, profile_id: &str, item_id: &str) -> rt::Result<StoredSessionProfileItem> {
        todo!()
    }

    /// The instructions (`""` when there are none) and the profile's revision.
    pub async fn read_instructions(&self, profile_id: &str) -> rt::Result<SessionProfileInstructionsResponse> {
        todo!()
    }

    /// Everything a preparer needs, read as one consistent snapshot (under the profile's queue), WITH secret values. `PROFILE_UNREADABLE` when
    /// the secrets file does not read: a profile chat must never launch with an MCP server silently missing its credentials.
    pub async fn read_source(&self, profile_id: &str) -> rt::Result<SessionProfileSource> {
        todo!()
    }

    /// [`read_source`](Self::read_source) plus a private copy of the chosen items' content, all taken in ONE turn of the profile's queue, so an
    /// edit of the profile cannot tear it (copy from profile): the skill and plugin directories are copied into `into` with the profile's layout
    /// (`skills/<id>/`, `plugins/<id>/`) and the skill and command documents are parsed. The answer's `source.dir` is `into`. Ids the profile does
    /// not have are skipped (the caller reports them).
    pub async fn snapshot_source(&self, profile_id: &str, item_ids: &[String], into: &str) -> rt::Result<SessionProfileSnapshot> {
        todo!()
    }

    /// The name a deleted profile had when it was deleted (`deleted.json`); `None` when unknown. Never fails.
    pub async fn deleted_name(&self, profile_id: &str) -> Option<String> {
        todo!()
    }

    /// A plugin item's cache slot: where the plugin flow puts its files (spec §4.5). An invalid profile id is 404 `PROFILE_NOT_FOUND`.
    pub fn plugin_cache_dir(&self, profile_id: &str, item_id: &str) -> rt::Result<String> {
        todo!()
    }

    // Profiles

    /// A new, empty profile.
    pub async fn create(&self, input: CreateStoredProfileInput) -> rt::Result<StoredSessionProfile> {
        todo!()
    }

    /// Creates the managed profile `spec` describes, or brings an existing one in line with it (one revision bump when anything differs).
    /// Idempotent: an unchanged profile is not rewritten. Managed names never collide with the user's. A profile with that id that is not this
    /// managed one is refused with 409 `PROFILE_CONFLICT`, and nothing is touched.
    pub async fn ensure_managed(&self, spec: &ManagedProfileSpec) -> rt::Result<EnsuredManagedProfile> {
        todo!()
    }

    /// Changes the named fields only.
    pub async fn update(&self, profile_id: &str, revision: &str, patch: UpdateStoredProfileInput) -> rt::Result<StoredSessionProfile> {
        todo!()
    }

    /// Deletes the profile; its name is kept in `deleted.json` for good (a chat of it falls back to Global with a notice that names it).
    pub async fn delete(&self, profile_id: &str, revision: &str, options: DeleteStoredProfileOptions) -> rt::Result<()> {
        todo!()
    }

    /// A full copy (items, instructions, secrets, plugin cache) under a new id and name.
    pub async fn duplicate(&self, profile_id: &str, name: Option<&str>) -> rt::Result<StoredSessionProfile> {
        todo!()
    }

    // Items

    /// Adds an item; its id is minted here.
    pub async fn create_item(&self, profile_id: &str, revision: &str, draft: SessionProfileItemDraft) -> rt::Result<CreatedStoredItem> {
        todo!()
    }

    /// Replaces an item's content; its kind cannot change.
    pub async fn update_item(
        &self,
        profile_id: &str,
        item_id: &str,
        revision: &str,
        draft: SessionProfileItemDraft,
    ) -> rt::Result<StoredSessionProfile> {
        todo!()
    }

    /// Turns an item on or off.
    pub async fn set_item_enabled(&self, profile_id: &str, item_id: &str, revision: &str, enabled: bool) -> rt::Result<StoredSessionProfile> {
        todo!()
    }

    /// Removes the item (an unreadable one too), then its files and secrets.
    pub async fn delete_item(&self, profile_id: &str, item_id: &str, revision: &str) -> rt::Result<StoredSessionProfile> {
        todo!()
    }

    /// `""` removes the instructions.
    pub async fn write_instructions(&self, profile_id: &str, revision: &str, text: &str) -> rt::Result<StoredSessionProfile> {
        todo!()
    }

    // Imports, copies, plugins, export (spec §4.5)

    /// Adds `entries` (and the instructions) to the profile in ONE mutation: one revision bump, all or nothing. A name the profile already has
    /// for an overlapping scope follows `options.on_conflict` (`fail` refuses the whole import); every rename, replace or skip is a note. Skill
    /// and plugin directories are copied without symlinks, capped, with the profile's modes; MCP secret values go to the secrets file.
    pub async fn import_items(
        &self,
        profile_id: &str,
        revision: &str,
        entries: Vec<SessionProfileImportEntry>,
        options: SessionProfileImportOptions,
    ) -> rt::Result<ImportedStoredItems> {
        todo!()
    }

    /// The profile as its export holds it, read under its queue: the manifest (unreadable items left out) and every file of its readable items
    /// and instructions. Never `secrets.json`.
    pub async fn read_export(&self, profile_id: &str) -> rt::Result<SessionProfileExportContent> {
        todo!()
    }

    /// A NEW profile from an export already extracted to `dir` and validated (`export.rs`): its items and files, a fresh id, revision 1, its name
    /// made unique. No secrets file: MCP secret values are never in an export.
    pub async fn create_from_export(&self, dir: &str, source: &SessionProfileManifestFile) -> rt::Result<StoredSessionProfile> {
        todo!()
    }
}

#[async_trait(?Send)]
impl SessionProfileReader for SessionProfileStore {
    async fn list(&self) -> rt::Result<StoredSessionProfileList> {
        SessionProfileStore::list(self).await
    }
    async fn read(&self, profile_id: &str) -> rt::Result<StoredSessionProfile> {
        SessionProfileStore::read(self, profile_id).await
    }
}

/// Orquester owns this profile (`manifest.managed`): hidden from users, edited only by [`SessionProfileStore::ensure_managed`].
pub fn is_managed(manifest: &SessionProfileManifestRecord) -> bool {
    manifest.managed.as_deref().is_some_and(|managed| !managed.is_empty())
}
