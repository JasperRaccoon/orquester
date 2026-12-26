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
use orq_agent_profile_infra_1::agent_profile::infra::backups::{BackupStore, ProfileBackups, ProfileBackupsOptions};
use orq_agent_profile_infra_1::agent_profile::infra::frontmatter::{
    Frontmatter, FrontmatterYamlOptions, frontmatter_from_json, merge_frontmatter, parse_markdown_document, serialize_markdown_document,
};
use orq_agent_profile_infra_1::agent_profile::infra::fs_write::{
    ProfileWriteOptions, read_text_if_exists, write_profile_file, write_profile_file_verified,
};
use orq_agent_profile_infra_1::agent_profile::infra::markdown_items::read_skill_files;
use orq_agent_profile_infra_1::agent_profile::infra::tree::{CopyEntryOptions, CopyTreeOptions, SymlinkPolicy, copy_entry, copy_tree, is_missing};
use orq_api_5::api_pkg::{
    CreateSessionProfileRequest, HookDraft, McpServerDraft, McpTransport, PROFILE_HOOK_EVENTS, SESSION_PROFILE_DESCRIPTION_MAX,
    SESSION_PROFILE_ICON_MAX, SESSION_PROFILE_KNOWLEDGE_COLLECTION_ID_PATTERN, SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX,
    SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX, SESSION_PROFILE_NAME_MAX, SecretEntryDraft, SessionProfileAgentId, SessionProfileAgentScope,
    SessionProfileErrorCode, SessionProfileImportConflictPolicy, SessionProfileInstructionsMode, SessionProfileInstructionsResponse,
    SessionProfileItemDraft, SessionProfileItemKind, SessionProfileListError, SessionProfilePluginDraft,
    SessionProfileSettingsDraft, UpdateSessionProfileRequest, is_valid_command_name, is_valid_mcp_server_name, is_valid_skill_name,
    session_profile_scope_problem,
};
use orq_config_3::config_pkg::{
    SESSION_PROFILE_ID_SCHEMA, SESSION_PROFILE_MANIFEST_VERSION, SessionProfileDeletedFile, SessionProfileHookRecord, SessionProfileItemEntry,
    SessionProfileItemRecord, SessionProfileItemRecordBody, SessionProfileItemRecordKind, SessionProfileItemSecrets, SessionProfileManifestFile,
    SessionProfileManifestRecord, SessionProfileMcpRecord, SessionProfileMcpTransport, SessionProfilePluginRecord, SessionProfilePluginSourceRecord,
    SessionProfileScopeRecord, SessionProfileSecretsFile, SessionProfileSettingsRecord, empty_session_profile_deleted, empty_session_profile_secrets,
    parse_session_profile_deleted, parse_session_profile_manifest, parse_session_profile_secrets, serialize_session_profile_deleted,
    serialize_session_profile_manifest, serialize_session_profile_secrets, session_profile_deleted_file, session_profile_dir,
    session_profile_sources_dir,
};
use orq_root_3::session_profiles::errors::{SessionProfileError, session_profile_errors as errors};
use orq_root_3::session_profiles::files::{PLUGIN_TREE_CAPS, SKILL_TREE_CAPS, ZipEntry, measure_tree, normalize_profile_modes};
use orq_root_3::session_profiles::layout::{PROFILE_DIR_MODE, PROFILE_FILE_MODE, ProfileLayout, profile_layout};
use orq_root_3::session_profiles::resolve::SessionProfileSource;
use rt::crypto::random_uuid;
use rt::date::Date;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json::{self, Map, Value};
use rt::path::join;
use rt::sort::sort;
use rt::{Deferred, Promise, str16};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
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
        /// TS `plugin.source`; a copied one keeps the keys this build does not know.
        source: Option<SessionProfilePluginSourceRecord>,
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

/// Largest export, in bytes of file content.
const EXPORT_MAX_BYTES: i64 = 200 * 1024 * 1024;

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

/// The queue key of the catalog-wide slot (never a valid profile id).
const CATALOG: &str = "*catalog*";

/// The queue key of `deleted.json` (never a valid profile id); taken inside a profile's slot, never around one.
const DELETED: &str = "*deleted*";

/// The store never keeps backups of its own files: the profile itself is the owner's data, and a backup would copy secrets around.
struct NoBackups;
#[async_trait(?Send)]
impl BackupStore for NoBackups {
    async fn save(&self, _agent: &str, _path: &str) -> rt::Result<Option<String>> {
        Ok(None)
    }
    async fn restore(&self, backup_path: &str, target: &str) -> rt::Result<()> {
        ProfileBackups::new(ProfileBackupsOptions::default()).restore(backup_path, target).await
    }
}
/// TS `WRITE`.
fn write_options() -> ProfileWriteOptions {
    ProfileWriteOptions::new(Rc::new(NoBackups), "session-profiles").with_default_mode(PROFILE_FILE_MODE)
}

/// Runs tasks one at a time per key: each key's last task, settled once it is done.
#[derive(Default)]
struct KeyedQueue {
    tails: RefCell<HashMap<String, Promise<()>>>,
}
impl KeyedQueue {
    /// `task` runs to its end once `key`'s earlier ones are done, also when the answer is dropped.
    async fn run<T: 'static>(self: &Rc<Self>, key: &str, task: impl Future<Output = T> + 'static) -> T {
        let done = Deferred::new();
        let tail = done.promise();
        let previous = self.tails.borrow_mut().insert(key.to_owned(), tail.clone());
        let result = Rc::new(RefCell::new(None));
        let (queue, key, own, slot) = (self.clone(), key.to_owned(), tail.clone(), result.clone());
        rt::spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            let settled = task.await;
            slot.replace(Some(settled));
            let mut tails = queue.tails.borrow_mut();
            if tails.get(&key).is_some_and(|last| last.ptr_eq(&own)) {
                tails.remove(&key);
            }
            drop(tails);
            done.resolve(());
        })
        .detach();
        tail.await;
        result.take().expect("a queued task leaves its result")
    }
}

/// Undoes what a failed mutation did before its commit.
enum Undo {
    /// Removes a new file or directory.
    Remove(String),
    /// Puts a rewritten file's text back (`None`: there was no file).
    Restore { path: String, previous: Option<String> },
}
impl Undo {
    async fn run(self) -> rt::Result<()> {
        match self {
            Self::Remove(path) => fs::rm(&path, RmOptions::RECURSIVE_FORCE).await,
            Self::Restore { path, previous: None } => fs::rm(&path, RmOptions::FORCE).await,
            Self::Restore { path, previous: Some(previous) } => write_profile_file(&path, previous, &write_options()).await.map(drop),
        }
    }
}

/// An item whose files and secrets go after the commit.
struct RemovedItem {
    item_id: String,
    /// `None`: an unreadable item, whose files can be of any kind.
    kind: Option<SessionProfileItemRecordKind>,
    /// Drops the item's secrets also when they do not read: a delete does, an import that replaces the item leaves them.
    unreadable_secrets: bool,
}

struct MutationState {
    profile_id: String,
    layout: ProfileLayout,
    file: SessionProfileManifestFile,
    now: String,
    /// The secrets file, read on first use ([`MutationState::secrets`]).
    loaded_secrets: Option<SessionProfileSecretsFile>,
    /// Set when the secrets file must be written before the manifest.
    secrets_dirty: bool,
    /// Undo steps for files a failed mutation wrote before its commit.
    rollback: Vec<Undo>,
    /// Cleanups after the commit. Best effort.
    after_commit: Vec<RemovedItem>,
}
impl MutationState {
    async fn secrets(&mut self) -> rt::Result<&mut SessionProfileSecretsFile> {
        let secrets = match self.loaded_secrets.take() {
            Some(secrets) => secrets,
            None => read_secrets(&self.profile_id, &self.layout).await?,
        };
        Ok(self.loaded_secrets.insert(secrets))
    }

    /// Reads `path`'s text now and registers its restore on the rollback: a file written before the manifest (the commit) must not keep the new
    /// text when the commit fails. Answers the text (`None` = no file; the rollback then removes what the mutation wrote).
    async fn keep_for_rollback(&mut self, path: &str) -> rt::Result<Option<String>> {
        let previous = read_text_if_exists(path).await?;
        self.rollback.push(Undo::Restore { path: path.to_owned(), previous: previous.clone() });
        Ok(previous)
    }

    fn item_index(&self, item_id: &str) -> rt::Result<usize> {
        let index = self.file.items.iter().position(|entry| entry_id(entry) == Some(item_id));
        index.ok_or_else(|| errors::item_not_found(item_id).into())
    }

    /// Removes an item inside a mutation; its files and secrets go after the commit.
    fn drop_item(&mut self, item_id: &str, unreadable_secrets: bool) {
        let Some(index) = self.file.items.iter().position(|entry| entry_id(entry) == Some(item_id)) else { return };
        let entry = self.file.items.remove(index);
        let kind = entry.record().map(SessionProfileItemRecord::kind);
        self.after_commit.push(RemovedItem { item_id: item_id.to_owned(), kind, unreadable_secrets });
    }

    /// Removes `removed`'s files, then its secrets.
    async fn clean_up(&mut self, removed: RemovedItem) -> rt::Result<()> {
        let RemovedItem { item_id, kind, unreadable_secrets } = removed;
        let is = |wanted| kind.is_none_or(|kind| kind == wanted);
        if is(SessionProfileItemRecordKind::Skill) {
            fs::rm(&self.layout.skill_dir(&item_id), RmOptions::RECURSIVE_FORCE).await?;
        }
        if is(SessionProfileItemRecordKind::Command) {
            fs::rm(&self.layout.command_file(&item_id), RmOptions::FORCE).await?;
        }
        if is(SessionProfileItemRecordKind::Plugin) {
            fs::rm(&self.layout.plugin_cache_dir(&item_id), RmOptions::RECURSIVE_FORCE).await?;
        }
        let layout = self.layout.clone();
        let secrets = self.secrets().await?;
        let stored = secrets.items.shift_remove(&item_id).is_some();
        let unreadable = unreadable_secrets && json::delete(&mut secrets.unreadable, &item_id).is_some();
        if stored || unreadable {
            write_secrets(&layout, secrets).await?;
        }
        Ok(())
    }
}

/// An item as [`SessionProfileStore::apply_draft`] stores it: a wire draft, or one an import makes. The scope is of the stored kind.
struct ItemDraft {
    agents: Option<SessionProfileScopeRecord>,
    enabled: Option<bool>,
    content: ItemDraftContent,
}
enum ItemDraftContent {
    Document { skill: bool, name: String, frontmatter: Frontmatter, body: String },
    Mcp(McpServerDraft),
    Hook { name: Option<String>, hook: HookDraft },
    Plugin(SessionProfilePluginDraft),
}
impl ItemDraft {
    fn kind(&self) -> SessionProfileItemKind {
        match self.content {
            ItemDraftContent::Document { skill: true, .. } => SessionProfileItemKind::Skill,
            ItemDraftContent::Document { skill: false, .. } => SessionProfileItemKind::Command,
            ItemDraftContent::Mcp(_) => SessionProfileItemKind::Mcp,
            ItemDraftContent::Hook { .. } => SessionProfileItemKind::Hook,
            ItemDraftContent::Plugin(_) => SessionProfileItemKind::Plugin,
        }
    }
}
impl From<SessionProfileItemDraft> for ItemDraft {
    fn from(draft: SessionProfileItemDraft) -> Self {
        let (agents, enabled) = (draft.agents().map(scope_record), draft.enabled());
        let content = match draft {
            SessionProfileItemDraft::Skill { document, .. } => ItemDraftContent::Document {
                skill: true,
                name: document.name,
                frontmatter: frontmatter_from_json(&document.frontmatter),
                body: document.body,
            },
            SessionProfileItemDraft::Command { document, .. } => ItemDraftContent::Document {
                skill: false,
                name: document.name,
                frontmatter: frontmatter_from_json(&document.frontmatter),
                body: document.body,
            },
            SessionProfileItemDraft::Mcp { mcp, .. } => ItemDraftContent::Mcp(mcp),
            SessionProfileItemDraft::Hook { name, hook, .. } => ItemDraftContent::Hook { name, hook },
            SessionProfileItemDraft::Plugin { plugin, .. } => ItemDraftContent::Plugin(plugin),
        };
        Self { agents, enabled, content }
    }
}

fn has_control_chars(value: &str) -> bool {
    value.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
}

fn entry_id(entry: &SessionProfileItemEntry) -> Option<&str> {
    match entry {
        SessionProfileItemEntry::Ok { record } => Some(&record.id),
        SessionProfileItemEntry::Unreadable { id, .. } => id.as_deref(),
    }
}

pub(super) fn scopes_overlap(a: &SessionProfileScopeRecord, b: &SessionProfileScopeRecord) -> bool {
    match (a, b) {
        (SessionProfileScopeRecord::Agents(a), SessionProfileScopeRecord::Agents(b)) => a.iter().any(|agent| b.contains(agent)),
        _ => true,
    }
}

async fn dir_has_entries(path: &str) -> bool {
    fs::readdir(path).await.is_ok_and(|names| !names.is_empty())
}

async fn file_exists(path: &str) -> bool {
    fs::stat(path).await.is_ok_and(|st| st.is_file())
}

async fn read_manifest(profile_id: &str, layout: &ProfileLayout) -> rt::Result<SessionProfileManifestFile> {
    let unreadable = |detail: &str| rt::Error::from(errors::unreadable(profile_id, detail));
    let text = read_text_if_exists(&layout.manifest).await.map_err(|error| unreadable(error.message()))?;
    let Some(text) = text else {
        if fs::stat(&layout.dir).await.is_err() {
            return Err(errors::not_found(profile_id).into());
        }
        return Err(unreadable("its profile.json is missing."));
    };
    let file = parse_manifest_text(&text).map_err(|error| unreadable(error.message()))?;
    if file.manifest.id != profile_id {
        return Err(unreadable("its manifest names another profile id."));
    }
    Ok(file)
}
fn parse_manifest_text(text: &str) -> rt::Result<SessionProfileManifestFile> {
    parse_session_profile_manifest(&json::parse(text)?)
}

async fn read_stored(layout: &ProfileLayout, file: SessionProfileManifestFile) -> StoredSessionProfile {
    let instructions = fs::stat(&layout.instructions).await;
    let mut cached_plugins = IndexSet::new();
    for record in file.items.iter().filter_map(SessionProfileItemEntry::record) {
        if record.kind() == SessionProfileItemRecordKind::Plugin && dir_has_entries(&layout.plugin_cache_dir(&record.id)).await {
            cached_plugins.insert(record.id.clone());
        }
    }
    StoredSessionProfile {
        dir: layout.dir.clone(),
        manifest: file.manifest,
        items: file.items,
        has_instructions: instructions.is_ok_and(|st| st.is_file() && st.size > 0),
        cached_plugins,
    }
}

async fn read_secrets(profile_id: &str, layout: &ProfileLayout) -> rt::Result<SessionProfileSecretsFile> {
    let Some(text) = read_text_if_exists(&layout.secrets).await? else { return Ok(empty_session_profile_secrets()) };
    let parsed = json::parse(&text).and_then(|value| parse_session_profile_secrets(&value));
    // Never the parser's message: it could quote a value.
    parsed.map_err(|_| errors::unreadable(profile_id, "its secrets.json does not read.").into())
}

async fn write_manifest(layout: &ProfileLayout, file: &SessionProfileManifestFile) -> rt::Result<()> {
    let options = write_options().verified(|text| parse_manifest_text(text).map(drop));
    write_profile_file_verified(&layout.manifest, serialize_session_profile_manifest(file), &options).await?;
    Ok(())
}

async fn write_secrets(layout: &ProfileLayout, file: &SessionProfileSecretsFile) -> rt::Result<()> {
    // A write keeps an existing file's mode: make sure that mode is 0600 first.
    let _ = fs::chmod(&layout.secrets, PROFILE_FILE_MODE).await;
    write_profile_file(&layout.secrets, serialize_session_profile_secrets(file), &write_options()).await?;
    Ok(())
}

/// Writes the instructions; `""` removes them.
async fn write_instructions_file(path: &str, text: &str) -> rt::Result<()> {
    if text.is_empty() {
        return fs::rm(path, RmOptions::FORCE).await;
    }
    write_profile_file(path, text, &write_options()).await?;
    Ok(())
}

async fn read_document(path: &str) -> rt::Result<StoredSessionProfileDocument> {
    let Some(text) = read_text_if_exists(path).await? else { return Ok(StoredSessionProfileDocument::default()) };
    match parse_markdown_document(&text, FrontmatterYamlOptions::default()) {
        Ok(document) => Ok(StoredSessionProfileDocument { frontmatter: document.frontmatter, body: document.body }),
        Err(error) => Err(errors::invalid_item(format!("The item's file does not parse: {}", error.message())).into()),
    }
}

const COPY_REFUSING_SYMLINKS: CopyTreeOptions = CopyTreeOptions { refuse_symlinks: true };

/// Copies `src` to `dest` when there is something at `src`.
async fn copy_if_there(src: &str, dest: &str) -> rt::Result<()> {
    if fs::lstat(src).await.is_ok() {
        copy_tree(src, dest, COPY_REFUSING_SYMLINKS).await?;
    }
    Ok(())
}

async fn make_dir(path: &str) -> rt::Result<()> {
    fs::mkdir(path, MkdirOptions::RECURSIVE.mode(PROFILE_DIR_MODE)).await?;
    Ok(())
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
        self.ensure_root().await?;
        for name in fs::readdir(&self.root()).await? {
            if name.starts_with(".tmp-") || name.starts_with(".trash-") {
                fs::rm(&join(&[&self.root(), &name]), RmOptions::RECURSIVE_FORCE).await?;
            }
        }
        Ok(())
    }

    // Reads

    /// See [`SessionProfileReader::list`].
    pub async fn list(&self) -> rt::Result<StoredSessionProfileList> {
        let dirents = match fs::readdir_types(&self.root()).await {
            Err(error) if is_missing(&error) => return Ok(StoredSessionProfileList::default()),
            read => read?,
        };
        let mut names: Vec<String> =
            dirents.into_iter().filter(|dirent| dirent.is_directory() && !dirent.name.starts_with('.')).map(|dirent| dirent.name).collect();
        sort(&mut names);
        let mut list = StoredSessionProfileList::default();
        for name in names {
            match self.read(&name).await {
                Ok(profile) => list.profiles.push(profile),
                Err(error) => list.errors.push(SessionProfileListError { profile_id: name, message: error.message().to_owned() }),
            }
        }
        Ok(list)
    }

    /// See [`SessionProfileReader::read`].
    pub async fn read(&self, profile_id: &str) -> rt::Result<StoredSessionProfile> {
        let layout = self.layout(profile_id)?;
        let file = read_manifest(profile_id, &layout).await?;
        Ok(read_stored(&layout, file).await)
    }

    /// One item with its content.
    pub async fn read_item(&self, profile_id: &str, item_id: &str) -> rt::Result<StoredSessionProfileItem> {
        let layout = self.layout(profile_id)?;
        let file = read_manifest(profile_id, &layout).await?;
        let record = match file.items.into_iter().find(|entry| entry_id(entry) == Some(item_id)) {
            None => return Err(errors::item_not_found(item_id).into()),
            Some(SessionProfileItemEntry::Unreadable { error, .. }) => {
                return Err(errors::invalid_item(format!("Item \"{item_id}\" could not be read: {error}")).into());
            }
            Some(SessionProfileItemEntry::Ok { record }) => record,
        };
        let mut item = StoredSessionProfileItem { record, document: None, files: None, cached: None };
        let id = &item.record.id;
        match item.record.kind() {
            SessionProfileItemRecordKind::Skill => {
                item.document = Some(read_document(&layout.skill_file(id)).await?);
                let mut files = read_skill_files(&layout.skill_dir(id)).await?;
                files.retain(|path| path != "SKILL.md");
                item.files = Some(files);
            }
            SessionProfileItemRecordKind::Command => item.document = Some(read_document(&layout.command_file(id)).await?),
            SessionProfileItemRecordKind::Plugin => item.cached = Some(dir_has_entries(&layout.plugin_cache_dir(id)).await),
            SessionProfileItemRecordKind::Mcp | SessionProfileItemRecordKind::Hook => {}
        }
        Ok(item)
    }

    /// The instructions (`""` when there are none) and the profile's revision.
    pub async fn read_instructions(&self, profile_id: &str) -> rt::Result<SessionProfileInstructionsResponse> {
        let (this, id) = (self.this(), profile_id.to_owned());
        let read = async move {
            let layout = this.layout(&id)?;
            let file = read_manifest(&id, &layout).await?;
            let text = read_text_if_exists(&layout.instructions).await?.unwrap_or_default();
            Ok(SessionProfileInstructionsResponse { text, revision: file.manifest.revision.to_string() })
        };
        self.queue.run(profile_id, read).await
    }

    /// Everything a preparer needs, read as one consistent snapshot (under the profile's queue), WITH secret values. `PROFILE_UNREADABLE` when
    /// the secrets file does not read: a profile chat must never launch with an MCP server silently missing its credentials.
    pub async fn read_source(&self, profile_id: &str) -> rt::Result<SessionProfileSource> {
        let (this, id) = (self.this(), profile_id.to_owned());
        self.queue.run(profile_id, async move { this.read_source_now(&id).await }).await
    }

    /// [`read_source`](Self::read_source) plus a private copy of the chosen items' content, all taken in ONE turn of the profile's queue, so an
    /// edit of the profile cannot tear it (copy from profile): the skill and plugin directories are copied into `into` with the profile's layout
    /// (`skills/<id>/`, `plugins/<id>/`) and the skill and command documents are parsed. The answer's `source.dir` is `into`. Ids the profile does
    /// not have are skipped (the caller reports them).
    pub async fn snapshot_source(&self, profile_id: &str, item_ids: &[String], into: &str) -> rt::Result<SessionProfileSnapshot> {
        let (this, id, into) = (self.this(), profile_id.to_owned(), into.to_owned());
        let item_ids: IndexSet<String> = item_ids.iter().cloned().collect();
        let snapshot = async move {
            let source = this.read_source_now(&id).await?;
            let layout = this.layout(&id)?;
            let copy = profile_layout(&into);
            let mut documents = IndexMap::new();
            for item_id in item_ids {
                let entry = source.items.iter().find(|entry| entry_id(entry) == Some(&item_id));
                let Some(record) = entry.and_then(SessionProfileItemEntry::record) else { continue };
                match record.kind() {
                    SessionProfileItemRecordKind::Skill => {
                        documents.insert(item_id.clone(), read_document(&layout.skill_file(&item_id)).await?);
                        copy_if_there(&layout.skill_dir(&item_id), &copy.skill_dir(&item_id)).await?;
                    }
                    SessionProfileItemRecordKind::Command => {
                        documents.insert(item_id.clone(), read_document(&layout.command_file(&item_id)).await?);
                    }
                    SessionProfileItemRecordKind::Plugin => {
                        copy_if_there(&layout.plugin_cache_dir(&item_id), &copy.plugin_cache_dir(&item_id)).await?;
                    }
                    SessionProfileItemRecordKind::Mcp | SessionProfileItemRecordKind::Hook => {}
                }
            }
            Ok(SessionProfileSnapshot { source: SessionProfileSource { dir: into, ..source }, documents })
        };
        self.queue.run(profile_id, snapshot).await
    }

    /// The name a deleted profile had when it was deleted (`deleted.json`); `None` when unknown. Never fails.
    pub async fn deleted_name(&self, profile_id: &str) -> Option<String> {
        let mut file = self.read_deleted().await.ok()?;
        file.profiles.shift_remove(profile_id).map(|entry| entry.name)
    }

    /// A plugin item's cache slot: where the plugin flow puts its files (spec §4.5). An invalid profile id is 404 `PROFILE_NOT_FOUND`.
    pub fn plugin_cache_dir(&self, profile_id: &str, item_id: &str) -> rt::Result<String> {
        Ok(self.layout(profile_id)?.plugin_cache_dir(item_id))
    }

    // Profiles

    /// A new, empty profile.
    pub async fn create(&self, input: CreateStoredProfileInput) -> rt::Result<StoredSessionProfile> {
        let this = self.this();
        let create = async move {
            let name = profile_name(&input.name)?;
            this.assert_name_free(&name, None).await?;
            let id = (this.new_id)();
            let now = (this.now)().to_iso_string()?;
            let manifest = SessionProfileManifestRecord {
                version: SESSION_PROFILE_MANIFEST_VERSION,
                id: id.clone(),
                name,
                icon: icon_field(input.icon)?,
                description: profile_description(input.description.unwrap_or_default())?,
                revision: 1,
                created_at: now.clone(),
                updated_at: now,
                settings: merge_settings(SessionProfileSettingsRecord::default(), input.settings)?,
                managed: None,
                extra: Map::new(),
                key_order: Default::default(),
            };
            let file = SessionProfileManifestFile { manifest, items: Vec::new() };
            this.materialize(&id, async |tmp: &str| write_manifest(&profile_layout(tmp), &file).await).await?;
            this.read(&id).await
        };
        self.queue.run(CATALOG, create).await
    }

    /// Creates the managed profile `spec` describes, or brings an existing one in line with it (one revision bump when anything differs).
    /// Idempotent: an unchanged profile is not rewritten. Managed names never collide with the user's. A profile with that id that is not this
    /// managed one is refused with 409 `PROFILE_CONFLICT`, and nothing is touched.
    pub async fn ensure_managed(&self, spec: &ManagedProfileSpec) -> rt::Result<EnsuredManagedProfile> {
        let (this, spec) = (self.this(), spec.clone());
        self.queue.run(CATALOG, async move { this.ensure_managed_now(spec).await }).await
    }

    /// Changes the named fields only.
    pub async fn update(&self, profile_id: &str, revision: &str, patch: UpdateStoredProfileInput) -> rt::Result<StoredSessionProfile> {
        let renames = patch.name.is_some();
        let (this, id, revision) = (self.this(), profile_id.to_owned(), revision.to_owned());
        let apply = async move {
            let UpdateStoredProfileInput { name, icon, description, settings } = patch;
            let change = async |store: &Self, state: &mut MutationState| {
                if let Some(name) = name {
                    let name = profile_name(&name)?;
                    if name.to_lowercase() != state.file.manifest.name.to_lowercase() {
                        store.assert_name_free(&name, Some(&state.profile_id)).await?;
                    }
                    state.file.manifest.name = name;
                }
                let manifest = &mut state.file.manifest;
                if let Some(icon) = icon {
                    manifest.icon = None;
                    manifest.note_keys();
                    manifest.icon = icon_field(icon)?;
                }
                if let Some(description) = description {
                    manifest.description = profile_description(description)?;
                }
                if settings.is_some() {
                    manifest.settings = merge_settings(manifest.settings.clone(), settings)?;
                }
                Ok(())
            };
            this.mutate(&id, &revision, false, change).await
        };
        let (profile, ()) = if renames { self.queue.run(CATALOG, apply).await? } else { apply.await? };
        Ok(profile)
    }

    /// Deletes the profile; its name is kept in `deleted.json` for good (a chat of it falls back to Global with a notice that names it).
    pub async fn delete(&self, profile_id: &str, revision: &str, options: DeleteStoredProfileOptions) -> rt::Result<()> {
        let (this, id, revision) = (self.this(), profile_id.to_owned(), revision.to_owned());
        let delete = async move {
            let layout = this.layout(&id)?;
            let file = read_manifest(&id, &layout).await?;
            if is_managed(&file.manifest) {
                return Err(errors::not_found(&id).into());
            }
            if file.manifest.revision.to_string() != revision {
                return Err(errors::conflict().into());
            }
            // Its name first (kept for good): a chat of this profile falls back to Global at its next start, maybe after a restart, with a
            // notice that names the profile (spec §5.6).
            let (store, deleted, name) = (this.clone(), id.clone(), file.manifest.name);
            this.queue.run(DELETED, async move { store.record_deleted(&deleted, name).await }).await?;
            if let Some(precondition) = options.precondition {
                precondition()?;
            }
            let trash = join(&[&this.root(), &format!(".trash-{id}-{}", random_uuid())]);
            fs::rename(&layout.dir, &trash).await?;
            fs::rm(&trash, RmOptions::RECURSIVE_FORCE).await
        };
        self.queue.run(profile_id, delete).await
    }

    /// A full copy (items, instructions, secrets, plugin cache) under a new id and name.
    pub async fn duplicate(&self, profile_id: &str, name: Option<&str>) -> rt::Result<StoredSessionProfile> {
        let (this, id, name) = (self.this(), profile_id.to_owned(), name.map(str::to_owned));
        let duplicate = async move {
            let (store, source_id) = (this.clone(), id.clone());
            this.queue.run(&id, async move { store.duplicate_now(&source_id, name.as_deref()).await }).await
        };
        self.queue.run(CATALOG, duplicate).await
    }

    // Items

    /// Adds an item; its id is minted here.
    pub async fn create_item(&self, profile_id: &str, revision: &str, draft: SessionProfileItemDraft) -> rt::Result<CreatedStoredItem> {
        let change = async |store: &Self, state: &mut MutationState| {
            let id = (store.new_id)();
            let record = store.apply_draft(state, &id, None, draft.into()).await?;
            state.file.items.push(SessionProfileItemEntry::Ok { record });
            Ok(id)
        };
        let (profile, item_id) = self.mutate(profile_id, revision, false, change).await?;
        Ok(CreatedStoredItem { profile, item_id })
    }

    /// Replaces an item's content; its kind cannot change.
    pub async fn update_item(
        &self,
        profile_id: &str,
        item_id: &str,
        revision: &str,
        draft: SessionProfileItemDraft,
    ) -> rt::Result<StoredSessionProfile> {
        let item_id = item_id.to_owned();
        let change = async move |store: &Self, state: &mut MutationState| {
            let index = state.item_index(&item_id)?;
            let Some(existing) = state.file.items.get(index).and_then(SessionProfileItemEntry::record).cloned() else {
                return Err(delete_it_instead(&item_id));
            };
            if existing.kind().as_str() != draft.kind().as_str() {
                return Err(errors::invalid_item(format!("Item \"{item_id}\" is a {}, not a {}.", existing.kind(), draft.kind())).into());
            }
            let record = store.apply_draft(state, &item_id, Some(&existing), draft.into()).await?;
            if let Some(entry) = state.file.items.get_mut(index) {
                *entry = SessionProfileItemEntry::Ok { record };
            }
            Ok(())
        };
        let (profile, ()) = self.mutate(profile_id, revision, false, change).await?;
        Ok(profile)
    }

    /// Turns an item on or off.
    pub async fn set_item_enabled(&self, profile_id: &str, item_id: &str, revision: &str, enabled: bool) -> rt::Result<StoredSessionProfile> {
        let item_id = item_id.to_owned();
        let change = async move |_: &Self, state: &mut MutationState| {
            let index = state.item_index(&item_id)?;
            let Some(SessionProfileItemEntry::Ok { record }) = state.file.items.get_mut(index) else { return Err(delete_it_instead(&item_id)) };
            record.enabled = enabled;
            record.updated_at = Some(state.now.clone());
            Ok(())
        };
        let (profile, ()) = self.mutate(profile_id, revision, false, change).await?;
        Ok(profile)
    }

    /// Removes the item (an unreadable one too), then its files and secrets.
    pub async fn delete_item(&self, profile_id: &str, item_id: &str, revision: &str) -> rt::Result<StoredSessionProfile> {
        let item_id = item_id.to_owned();
        let change = async move |_: &Self, state: &mut MutationState| {
            state.item_index(&item_id)?;
            state.drop_item(&item_id, true);
            Ok(())
        };
        let (profile, ()) = self.mutate(profile_id, revision, false, change).await?;
        Ok(profile)
    }

    /// `""` removes the instructions.
    pub async fn write_instructions(&self, profile_id: &str, revision: &str, text: &str) -> rt::Result<StoredSessionProfile> {
        let text = text.to_owned();
        let change = async move |_: &Self, state: &mut MutationState| {
            let path = state.layout.instructions.clone();
            state.keep_for_rollback(&path).await?;
            write_instructions_file(&path, &text).await
        };
        let (profile, ()) = self.mutate(profile_id, revision, false, change).await?;
        Ok(profile)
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
        let change = async move |store: &Self, state: &mut MutationState| {
            let mut item_ids = Vec::new();
            let mut notes = Vec::new();
            if let Some(instructions) = &options.instructions {
                import_instructions(state, instructions).await?;
            }
            for entry in entries {
                let kind = entry.kind();
                let agents = import_scope(&entry);
                let mut name = import_name(&entry);
                let clashes = clashing(&state.file, &entry, &name, &agents);
                if !clashes.is_empty() {
                    let label = format!("{} \"{name}\"", kind_word(kind));
                    let single = matches!(kind, SessionProfileItemKind::Plugin | SessionProfileItemKind::Hook);
                    match options.on_conflict {
                        SessionProfileImportConflictPolicy::Fail => return Err(errors::item_exists(kind_word(kind), &name).into()),
                        SessionProfileImportConflictPolicy::Replace => {
                            for clash in &clashes {
                                state.drop_item(clash, false);
                            }
                            notes.push(format!("Replaced the profile's {label}."));
                        }
                        SessionProfileImportConflictPolicy::KeepBoth if !single => {
                            let free = free_name(&state.file, kind, &name, &agents)?;
                            notes.push(format!("Added the {label} as \"{free}\": the profile already has one."));
                            name = free;
                        }
                        // A plugin cannot be kept twice, nor can the same hook: keep-both skips them.
                        SessionProfileImportConflictPolicy::KeepBoth | SessionProfileImportConflictPolicy::Skip => {
                            notes.push(format!("Skipped the {label}: the profile already has it."));
                            continue;
                        }
                    }
                }
                let id = (store.new_id)();
                let record = store.apply_import(state, &id, entry, name, agents).await?;
                state.file.items.push(SessionProfileItemEntry::Ok { record });
                item_ids.push(id);
            }
            Ok((item_ids, notes))
        };
        let (profile, (item_ids, notes)) = self.mutate(profile_id, revision, false, change).await?;
        Ok(ImportedStoredItems { profile, item_ids, notes })
    }

    /// The profile as its export holds it, read under its queue: the manifest (unreadable items left out) and every file of its readable items
    /// and instructions. Never `secrets.json`.
    pub async fn read_export(&self, profile_id: &str) -> rt::Result<SessionProfileExportContent> {
        let (this, id) = (self.this(), profile_id.to_owned());
        let read = async move {
            let layout = this.layout(&id)?;
            let SessionProfileManifestFile { manifest, mut items } = read_manifest(&id, &layout).await?;
            items.retain(SessionProfileItemEntry::ok);
            // Depth first, in order: the next one to visit is the last.
            let mut pending = vec![(layout.instructions.clone(), "instructions.md".to_owned())];
            for SessionProfileItemRecord { id, body, .. } in items.iter().filter_map(SessionProfileItemEntry::record) {
                match body {
                    SessionProfileItemRecordBody::Skill => pending.push((layout.skill_dir(id), format!("skills/{id}"))),
                    SessionProfileItemRecordBody::Command => pending.push((layout.command_file(id), format!("commands/{id}.md"))),
                    SessionProfileItemRecordBody::Plugin { .. } => pending.push((layout.plugin_cache_dir(id), format!("plugins/{id}"))),
                    SessionProfileItemRecordBody::Mcp { .. } | SessionProfileItemRecordBody::Hook { .. } => {}
                }
            }
            pending.reverse();
            let mut files = Vec::new();
            let mut bytes = 0;
            while let Some((path, rel)) = pending.pop() {
                let st = match fs::lstat(&path).await {
                    Err(error) if is_missing(&error) => continue,
                    st => st?,
                };
                if st.is_directory() {
                    let mut names = fs::readdir(&path).await?;
                    sort(&mut names);
                    pending.extend(names.iter().rev().map(|name| (join(&[&path, name]), format!("{rel}/{name}"))));
                } else if st.is_file() {
                    bytes += st.size;
                    if bytes > EXPORT_MAX_BYTES {
                        let max = EXPORT_MAX_BYTES / 1024 / 1024;
                        return Err(errors::invalid(format!("The profile is larger than {max} MB and cannot be exported.")).into());
                    }
                    files.push(ZipEntry { path: rel, data: fs::read_file(&path).await?, mode: st.mode & 0o777 });
                }
                // Symlinks and special files are never part of a profile (see `files.rs`): left out.
            }
            Ok(SessionProfileExportContent { name: manifest.name.clone(), manifest: SessionProfileManifestFile { manifest, items }, files })
        };
        self.queue.run(profile_id, read).await
    }

    /// A NEW profile from an export already extracted to `dir` and validated (`export.rs`): its items and files, a fresh id, revision 1, its name
    /// made unique. No secrets file: MCP secret values are never in an export.
    pub async fn create_from_export(&self, dir: &str, source: &SessionProfileManifestFile) -> rt::Result<StoredSessionProfile> {
        let (this, dir, source) = (self.this(), dir.to_owned(), source.clone());
        self.queue.run(CATALOG, async move { this.create_from_export_now(&dir, source).await }).await
    }

    // Internals

    fn this(&self) -> Rc<Self> {
        self.this.upgrade().expect("a store is only used through its Rc")
    }

    async fn read_source_now(&self, profile_id: &str) -> rt::Result<SessionProfileSource> {
        let layout = self.layout(profile_id)?;
        let file = read_manifest(profile_id, &layout).await?;
        let secrets = read_secrets(profile_id, &layout).await?;
        let mut missing_content = IndexSet::new();
        for record in file.items.iter().filter_map(SessionProfileItemEntry::record) {
            let id = &record.id;
            let present = match record.kind() {
                SessionProfileItemRecordKind::Skill => file_exists(&layout.skill_file(id)).await,
                SessionProfileItemRecordKind::Command => file_exists(&layout.command_file(id)).await,
                SessionProfileItemRecordKind::Plugin => dir_has_entries(&layout.plugin_cache_dir(id)).await,
                SessionProfileItemRecordKind::Mcp | SessionProfileItemRecordKind::Hook => true,
            };
            if !present {
                missing_content.insert(id.clone());
            }
        }
        let SessionProfileManifestFile { manifest, items } = file;
        Ok(SessionProfileSource {
            profile_id: profile_id.to_owned(),
            revision: manifest.revision.to_string(),
            managed: manifest.managed.clone().filter(|_| is_managed(&manifest)),
            name: manifest.name,
            instructions: read_text_if_exists(&layout.instructions).await?.unwrap_or_default(),
            dir: layout.dir,
            settings: manifest.settings,
            items,
            secrets: secrets.items,
            missing_content,
        })
    }

    async fn ensure_managed_now(&self, spec: ManagedProfileSpec) -> rt::Result<EnsuredManagedProfile> {
        let name = profile_name(&spec.name)?;
        let ManagedProfileSpec { id, managed, name: _, description, settings, instructions } = spec;
        let description = profile_description(description)?;
        let instructions = match str16::trim(&instructions) {
            "" => String::new(),
            text => format!("{text}\n"),
        };
        let layout = self.layout(&id)?;
        let not_found = |error: &rt::Error| {
            error.downcast_ref::<SessionProfileError>().is_some_and(|error| error.code == SessionProfileErrorCode::ProfileNotFound)
        };
        let existing = match read_manifest(&id, &layout).await {
            Ok(file) => file,
            Err(error) if not_found(&error) => {
                let now = (self.now)().to_iso_string()?;
                let manifest = SessionProfileManifestRecord {
                    version: SESSION_PROFILE_MANIFEST_VERSION,
                    id: id.clone(),
                    name,
                    icon: None,
                    description,
                    revision: 1,
                    created_at: now.clone(),
                    updated_at: now,
                    settings,
                    managed: Some(managed),
                    extra: Map::new(),
                    key_order: Default::default(),
                };
                let file = SessionProfileManifestFile { manifest, items: Vec::new() };
                let build = async |tmp: &str| {
                    let layout = profile_layout(tmp);
                    if !instructions.is_empty() {
                        write_profile_file(&layout.instructions, &instructions, &write_options()).await?;
                    }
                    write_manifest(&layout, &file).await
                };
                self.materialize(&id, build).await?;
                return Ok(EnsuredManagedProfile { profile: self.read(&id).await?, changed: true });
            }
            Err(error) => return Err(error),
        };
        if existing.manifest.managed.as_ref() != Some(&managed) {
            return Err(errors::conflict().into());
        }
        let current_instructions = read_text_if_exists(&layout.instructions).await?.unwrap_or_default();
        let same = existing.manifest.name == name
            && existing.manifest.description == description
            && json::stringify(&existing.manifest.settings) == json::stringify(&settings)
            && existing.items.is_empty()
            && current_instructions == instructions;
        if same {
            return Ok(EnsuredManagedProfile { profile: read_stored(&layout, existing).await, changed: false });
        }
        let change = async move |_: &Self, state: &mut MutationState| {
            state.file.manifest.name = name;
            state.file.manifest.description = description;
            state.file.manifest.settings = settings;
            state.file.items.clear();
            let path = state.layout.instructions.clone();
            state.keep_for_rollback(&path).await?;
            write_instructions_file(&path, &instructions).await
        };
        let (profile, ()) = self.mutate(&id, &existing.manifest.revision.to_string(), true, change).await?;
        Ok(EnsuredManagedProfile { profile, changed: true })
    }

    async fn duplicate_now(&self, profile_id: &str, name: Option<&str>) -> rt::Result<StoredSessionProfile> {
        let source = self.layout(profile_id)?;
        let mut file = read_manifest(profile_id, &source).await?;
        if is_managed(&file.manifest) {
            return Err(errors::not_found(profile_id).into());
        }
        let new_name = match name {
            Some(name) => profile_name(name)?,
            None => self.copy_name(&file.manifest.name).await?,
        };
        self.assert_name_free(&new_name, None).await?;
        let id = (self.new_id)();
        let now = (self.now)().to_iso_string()?;
        file.manifest.id = id.clone();
        file.manifest.name = new_name;
        file.manifest.revision = 1;
        file.manifest.created_at = now.clone();
        file.manifest.updated_at = now;
        let build = async |tmp: &str| {
            fs::rm(tmp, RmOptions::RECURSIVE_FORCE).await?;
            copy_entry(&source.dir, tmp, CopyEntryOptions::new(SymlinkPolicy::Preserve)).await?;
            fs::chmod(tmp, PROFILE_DIR_MODE).await?;
            write_manifest(&profile_layout(tmp), &file).await
        };
        self.materialize(&id, build).await?;
        self.read(&id).await
    }

    async fn create_from_export_now(&self, dir: &str, source: SessionProfileManifestFile) -> rt::Result<StoredSessionProfile> {
        let wanted = profile_name(&source.manifest.name)?;
        let profiles = self.list().await?.profiles;
        let taken = profiles.iter().any(|profile| profile.manifest.name.to_lowercase() == wanted.to_lowercase());
        let name = if taken { self.copy_name(&wanted).await? } else { wanted };
        let id = (self.new_id)();
        let now = (self.now)().to_iso_string()?;
        let mut file = source;
        // An export never brings Orquester's own marks: the result is the user's profile, with no daemon-internal setting (`managed`,
        // `claude_builtin_tools`).
        file.manifest.managed = None;
        file.manifest.settings.claude_builtin_tools = None;
        file.manifest.version = SESSION_PROFILE_MANIFEST_VERSION;
        file.manifest.id = id.clone();
        file.manifest.name = name;
        file.manifest.revision = 1;
        file.manifest.created_at = now.clone();
        file.manifest.updated_at = now;
        let build = async |tmp: &str| {
            let (from, target) = (profile_layout(dir), profile_layout(tmp));
            let copy = async |src: String, dest: String| {
                if fs::lstat(&src).await.is_err() {
                    return Ok(());
                }
                make_dir(&join(&[&dest, ".."])).await?;
                copy_tree(&src, &dest, COPY_REFUSING_SYMLINKS).await.map(drop)
            };
            copy(from.instructions.clone(), target.instructions.clone()).await?;
            for SessionProfileItemRecord { id, body, .. } in file.items.iter().filter_map(SessionProfileItemEntry::record) {
                match body {
                    SessionProfileItemRecordBody::Skill => copy(from.skill_dir(id), target.skill_dir(id)).await?,
                    SessionProfileItemRecordBody::Command => copy(from.command_file(id), target.command_file(id)).await?,
                    SessionProfileItemRecordBody::Plugin { .. } => copy(from.plugin_cache_dir(id), target.plugin_cache_dir(id)).await?,
                    SessionProfileItemRecordBody::Mcp { .. } | SessionProfileItemRecordBody::Hook { .. } => {}
                }
            }
            normalize_profile_modes(tmp).await?;
            write_manifest(&target, &file).await
        };
        self.materialize(&id, build).await?;
        self.read(&id).await
    }

    /// Writes one imported item's content through [`apply_draft`](Self::apply_draft) (its validation, its rollback) and answers its record.
    async fn apply_import(
        &self,
        state: &mut MutationState,
        id: &str,
        entry: SessionProfileImportEntry,
        name: String,
        agents: SessionProfileScopeRecord,
    ) -> rt::Result<SessionProfileItemRecord> {
        let draft = |enabled, content| ItemDraft { agents: Some(agents), enabled, content };
        match entry {
            SessionProfileImportEntry::Skill { enabled, frontmatter, body, dir, .. } => {
                if let Some(dir) = dir {
                    measure_tree(&dir, SKILL_TREE_CAPS, &format!("The skill \"{name}\"")).await?;
                    make_dir(&state.layout.skills_dir).await?;
                    let skill_dir = state.layout.skill_dir(id);
                    state.rollback.push(Undo::Remove(skill_dir.clone()));
                    copy_tree(&dir, &skill_dir, COPY_REFUSING_SYMLINKS).await?;
                    normalize_profile_modes(&skill_dir).await?;
                }
                self.apply_draft(state, id, None, draft(enabled, ItemDraftContent::Document { skill: true, name, frontmatter, body })).await
            }
            SessionProfileImportEntry::Command { enabled, frontmatter, body, .. } => {
                self.apply_draft(state, id, None, draft(enabled, ItemDraftContent::Document { skill: false, name, frontmatter, body })).await
            }
            SessionProfileImportEntry::Mcp { enabled, server, .. } => {
                let secrets = |values: Option<IndexMap<String, String>>| {
                    values.map(|values| values.into_iter().map(|(key, value)| SecretEntryDraft::Value { key, value }).collect())
                };
                let PortableMcpServer { name: _, transport, command, args, cwd, env, url, headers, advanced } = server;
                let mcp = if transport == McpTransport::Stdio {
                    McpServerDraft { name, transport, command, args, cwd, env: secrets(env), advanced, ..McpServerDraft::default() }
                } else {
                    McpServerDraft { name, transport, url, headers: secrets(headers), advanced, ..McpServerDraft::default() }
                };
                self.apply_draft(state, id, None, draft(enabled, ItemDraftContent::Mcp(mcp))).await
            }
            SessionProfileImportEntry::Hook { enabled, name, hook, .. } => {
                self.apply_draft(state, id, None, draft(enabled, ItemDraftContent::Hook { name, hook })).await
            }
            SessionProfileImportEntry::Plugin { enabled, plugin, source, dir, .. } => {
                measure_tree(&dir, PLUGIN_TREE_CAPS, &format!("The plugin \"{name}\"")).await?;
                let plugin = SessionProfilePluginDraft { name, ..plugin };
                let mut record = self.apply_draft(state, id, None, draft(enabled, ItemDraftContent::Plugin(plugin))).await?;
                // `apply_draft` made the empty cache slot (and its rollback); the plugin's files take its place.
                let cache_dir = state.layout.plugin_cache_dir(id);
                fs::rm(&cache_dir, RmOptions::RECURSIVE_FORCE).await?;
                copy_tree(&dir, &cache_dir, COPY_REFUSING_SYMLINKS).await?;
                normalize_profile_modes(&cache_dir).await?;
                if let (SessionProfileItemRecordBody::Plugin { plugin }, Some(source)) = (&mut record.body, source) {
                    plugin.source = Some(json::to_value(&source));
                }
                Ok(record)
            }
        }
    }

    fn layout(&self, profile_id: &str) -> rt::Result<ProfileLayout> {
        if SESSION_PROFILE_ID_SCHEMA.safe_parse(&Value::from(profile_id)).is_err() {
            return Err(errors::not_found(profile_id).into());
        }
        Ok(profile_layout(&session_profile_dir(&self.appdir, profile_id)?))
    }

    async fn ensure_root(&self) -> rt::Result<()> {
        make_dir(&self.root()).await?;
        fs::chmod(&self.root(), PROFILE_DIR_MODE).await
    }

    /// Builds a new profile directory in a hidden temp dir, then renames it into place.
    async fn materialize(&self, id: &str, build: impl AsyncFnOnce(&str) -> rt::Result<()>) -> rt::Result<()> {
        self.ensure_root().await?;
        let tmp = join(&[&self.root(), &format!(".tmp-{id}-{}", random_uuid())]);
        let built = async {
            fs::mkdir(&tmp, MkdirOptions::new().mode(PROFILE_DIR_MODE)).await?;
            build(&tmp).await?;
            fs::rename(&tmp, &self.layout(id)?.dir).await
        }
        .await;
        if built.is_err() {
            let _ = fs::rm(&tmp, RmOptions::RECURSIVE_FORCE).await;
        }
        built
    }

    /// `deleted.json`: empty when missing; an error when it does not read (another version's, damaged).
    async fn read_deleted(&self) -> rt::Result<SessionProfileDeletedFile> {
        match read_text_if_exists(&session_profile_deleted_file(&self.appdir)).await? {
            None => Ok(empty_session_profile_deleted()),
            Some(text) => parse_session_profile_deleted(&json::parse(&text)?),
        }
    }

    /// Adds a deleted profile's name to `deleted.json`. A file that does not read is left alone (the notice then names no profile).
    async fn record_deleted(&self, profile_id: &str, name: String) -> rt::Result<()> {
        let Ok(mut file) = self.read_deleted().await else { return Ok(()) };
        json::delete(&mut file.unreadable, profile_id);
        let entry = file.profiles.entry(profile_id.to_owned()).or_default();
        entry.name = name;
        entry.deleted_at = Some((self.now)().to_iso_string()?);
        write_profile_file(&session_profile_deleted_file(&self.appdir), serialize_session_profile_deleted(&file), &write_options()).await?;
        Ok(())
    }

    /// Runs one mutation of a profile under its queue: revision check, change, secrets, manifest (the commit). Every file the change rewrites
    /// before the commit is restored when it fails ([`MutationState::keep_for_rollback`]; new files and dirs are removed by their own rollback
    /// entries). A managed profile (`manifest.managed`) is only changed by [`ensure_managed`](Self::ensure_managed) (`managed`); to anyone else it
    /// is not there.
    async fn mutate<T: 'static>(
        &self,
        profile_id: &str,
        revision: &str,
        managed: bool,
        change: impl AsyncFnOnce(&Self, &mut MutationState) -> rt::Result<T> + 'static,
    ) -> rt::Result<(StoredSessionProfile, T)> {
        let (this, id, revision) = (self.this(), profile_id.to_owned(), revision.to_owned());
        let mutation = async move {
            let layout = this.layout(&id)?;
            let file = read_manifest(&id, &layout).await?;
            if is_managed(&file.manifest) && !managed {
                return Err(errors::not_found(&id).into());
            }
            if file.manifest.revision.to_string() != revision {
                return Err(errors::conflict().into());
            }
            let mut state = MutationState {
                profile_id: id,
                layout,
                file,
                now: (this.now)().to_iso_string()?,
                loaded_secrets: None,
                secrets_dirty: false,
                rollback: Vec::new(),
                after_commit: Vec::new(),
            };
            let result = match this.commit(&mut state, change).await {
                Ok(result) => result,
                Err(error) => {
                    while let Some(undo) = state.rollback.pop() {
                        let _ = undo.run().await;
                    }
                    return Err(error);
                }
            };
            for removed in std::mem::take(&mut state.after_commit) {
                let _ = state.clean_up(removed).await;
            }
            Ok((read_stored(&state.layout, state.file).await, result))
        };
        self.queue.run(profile_id, mutation).await
    }

    async fn commit<T>(
        &self,
        state: &mut MutationState,
        change: impl AsyncFnOnce(&Self, &mut MutationState) -> rt::Result<T>,
    ) -> rt::Result<T> {
        let result = change(self, state).await?;
        if state.secrets_dirty && state.loaded_secrets.is_some() {
            let path = state.layout.secrets.clone();
            state.keep_for_rollback(&path).await?;
            let layout = state.layout.clone();
            write_secrets(&layout, state.secrets().await?).await?;
        }
        state.file.manifest.revision += 1;
        state.file.manifest.updated_at = state.now.clone();
        write_manifest(&state.layout, &state.file).await?;
        Ok(result)
    }

    async fn assert_name_free(&self, name: &str, except_id: Option<&str>) -> rt::Result<()> {
        let profiles = self.list().await?.profiles;
        let lower = name.to_lowercase();
        let taken = profiles.iter().map(|profile| &profile.manifest).any(|manifest| {
            !is_managed(manifest) && Some(manifest.id.as_str()) != except_id && manifest.name.to_lowercase() == lower
        });
        if taken { Err(errors::name_taken(name).into()) } else { Ok(()) }
    }

    async fn copy_name(&self, name: &str) -> rt::Result<String> {
        let profiles = self.list().await?.profiles;
        let taken: HashSet<String> =
            profiles.iter().filter(|profile| !is_managed(&profile.manifest)).map(|profile| profile.manifest.name.to_lowercase()).collect();
        let mut n = 1;
        loop {
            let suffix = if n == 1 { " copy".to_owned() } else { format!(" copy {n}") };
            let candidate = format!("{}{suffix}", str16::slice(name, 0, (SESSION_PROFILE_NAME_MAX - suffix.len()) as i64));
            if !taken.contains(&candidate.to_lowercase()) {
                return Ok(candidate);
            }
            n += 1;
        }
    }

    /// Validates `draft` against the profile and writes the item's content (skill / command document, secrets into the pending secrets file, a
    /// plugin's empty cache slot). Answers the record to store; `existing` is the stored record on an update (its unknown fields survive).
    async fn apply_draft(
        &self,
        state: &mut MutationState,
        id: &str,
        existing: Option<&SessionProfileItemRecord>,
        draft: ItemDraft,
    ) -> rt::Result<SessionProfileItemRecord> {
        let kind = draft.kind();
        let agents = draft.agents.clone().or_else(|| existing.map(|record| record.agents.clone())).unwrap_or_default();
        if (draft.agents.is_some() || existing.is_none())
            && let Some(problem) = session_profile_scope_problem(kind, &json::to_value(&agents))
        {
            return Err(errors::invalid_item(problem).into());
        }
        let mut record = SessionProfileItemRecord {
            id: id.to_owned(),
            name: String::new(),
            enabled: draft.enabled.or(existing.map(|record| record.enabled)).unwrap_or(true),
            agents: agents.clone(),
            description: None,
            created_at: existing.and_then(|record| record.created_at.clone()).or_else(|| Some(state.now.clone())),
            updated_at: Some(state.now.clone()),
            body: SessionProfileItemRecordBody::Skill,
            extra: existing.map(|record| record.extra.clone()).unwrap_or_default(),
            key_order: order_without(existing.map(|record| &record.key_order), &["mcp", "hook", "plugin", "description"]),
        };
        // Another kind's own keys (a hand edit) are not unknown ones: they go.
        for other in ["mcp", "hook", "plugin"] {
            json::delete(&mut record.extra, other);
        }
        let layout = state.layout.clone();

        match draft.content {
            ItemDraftContent::Document { skill, name, frontmatter, body } => {
                if !(if skill { is_valid_skill_name(&name) } else { is_valid_command_name(&name) }) {
                    let folders = if skill { "" } else { ", with at most one \"/\" folder level" };
                    let message = format!("\"{name}\" is not a valid {kind} name: use lowercase letters, digits and single hyphens{folders}.");
                    return Err(errors::invalid_name(message).into());
                }
                assert_unique(&state.file, kind, &name, &agents, id)?;
                let path = if skill { layout.skill_file(id) } else { layout.command_file(id) };
                let current = if existing.is_some() { read_document(&path).await?.frontmatter } else { Frontmatter::new() };
                let mut frontmatter = merge_frontmatter(&current, &frontmatter);
                if skill {
                    // A name already there keeps its place; a new one goes first.
                    if let Some(entry) = frontmatter.get_mut("name") {
                        *entry = name.as_str().into();
                    } else {
                        frontmatter.shift_insert(0, "name".to_owned(), name.as_str().into());
                    }
                }
                let description = str16::trim(frontmatter.get("description").and_then(|value| value.as_str()).unwrap_or_default()).to_owned();
                if skill && description.is_empty() {
                    let message = "A skill needs a description: the agent reads it to decide when to use the skill.";
                    return Err(errors::invalid_item(message).into());
                }
                let text = serialize_markdown_document(&frontmatter, &body, FrontmatterYamlOptions::default())?;
                if let Err(error) = parse_markdown_document(&text, FrontmatterYamlOptions::default()) {
                    return Err(errors::invalid_item(format!("The frontmatter cannot be written: {}", error.message())).into());
                }
                let skill_dir = layout.skill_dir(id);
                make_dir(if skill { &skill_dir } else { &layout.commands_dir }).await?;
                if existing.is_none() {
                    state.rollback.push(Undo::Remove(if skill { skill_dir } else { path.clone() }));
                } else {
                    state.keep_for_rollback(&path).await?;
                }
                let options = write_options().verified(|written| parse_markdown_document(written, FrontmatterYamlOptions::default()).map(drop));
                write_profile_file_verified(&path, text, &options).await?;
                record.body = if skill { SessionProfileItemRecordBody::Skill } else { SessionProfileItemRecordBody::Command };
                record.name = name;
                record.description = Some(description).filter(|description| !description.is_empty());
            }

            ItemDraftContent::Mcp(draft) => {
                validate_mcp_draft(&draft)?;
                assert_unique(&state.file, kind, &draft.name, &agents, id)?;
                let secrets = state.secrets().await?;
                let current = secrets.items.get(id);
                let env = apply_secret_drafts(draft.env, current.and_then(|current| current.env.as_ref()), "env")?;
                let headers = apply_secret_drafts(draft.headers, current.and_then(|current| current.headers.as_ref()), "headers")?;
                let entry = SessionProfileItemSecrets {
                    env: env.clone(),
                    headers: headers.clone(),
                    extra: current.map(|current| current.extra.clone()).unwrap_or_default(),
                    key_order: order_without(current.map(|current| &current.key_order), &["env", "headers"]),
                };
                if entry.env.is_some() || entry.headers.is_some() || !entry.extra.is_empty() {
                    secrets.items.insert(id.to_owned(), entry);
                } else {
                    secrets.items.shift_remove(id);
                }
                json::delete(&mut secrets.unreadable, id);
                state.secrets_dirty = true;
                let previous = existing.and_then(SessionProfileItemRecord::mcp);
                record.name = draft.name;
                let keys = |values: Option<IndexMap<String, String>>| values.map(|values| values.into_keys().collect());
                record.body = SessionProfileItemRecordBody::Mcp {
                    mcp: SessionProfileMcpRecord {
                        transport: match draft.transport {
                            McpTransport::Stdio => SessionProfileMcpTransport::Stdio,
                            McpTransport::Http => SessionProfileMcpTransport::Http,
                            McpTransport::Sse => SessionProfileMcpTransport::Sse,
                        },
                        command: draft.command,
                        args: draft.args,
                        cwd: draft.cwd,
                        env_keys: keys(env),
                        url: draft.url,
                        header_keys: keys(headers),
                        advanced: draft.advanced,
                        // boxes: "Run in box" (absent in the draft: the stored switch stays).
                        run_in_box: draft.run_in_box.or(previous.and_then(|previous| previous.run_in_box)),
                        extra: previous.map(|previous| previous.extra.clone()).unwrap_or_default(),
                        key_order: order_without(
                            previous.map(|previous| &previous.key_order),
                            &["transport", "command", "args", "cwd", "envKeys", "url", "headerKeys", "advanced"],
                        ),
                    },
                };
            }

            ItemDraftContent::Hook { name, hook } => {
                let agent = match &agents {
                    SessionProfileScopeRecord::Agents(agents) => agents.first().map(String::as_str).unwrap_or("undefined"),
                    // A stored hook for `"all"` (a hand edit): `"all"[0]`, which is no agent.
                    SessionProfileScopeRecord::All => "a",
                };
                validate_hook_draft(&hook, agent)?;
                let name = [name.as_deref().map(str16::trim), existing.map(|existing| existing.name.as_str())].into_iter().flatten();
                let name = name.into_iter().find(|name| !name.is_empty()).unwrap_or(&hook.event).to_owned();
                if has_control_chars(&name) || str16::len(&name) > 200 {
                    return Err(errors::invalid_name("A hook's name must be one line of at most 200 characters.").into());
                }
                let previous = existing.and_then(SessionProfileItemRecord::hook);
                record.name = name;
                record.body = SessionProfileItemRecordBody::Hook {
                    hook: SessionProfileHookRecord {
                        event: hook.event,
                        matcher: hook.matcher.filter(|matcher| !matcher.is_empty()),
                        command: hook.command,
                        timeout_sec: hook.timeout_sec,
                        extra: previous.map(|previous| previous.extra.clone()).unwrap_or_default(),
                        key_order: order_without(previous.map(|previous| &previous.key_order), &["event", "matcher", "command", "timeoutSec"]),
                    },
                };
            }

            ItemDraftContent::Plugin(plugin) => {
                for (field, value, max) in [
                    ("name", Some(&plugin.name), 200),
                    ("marketplace", plugin.marketplace.as_ref(), 200),
                    ("version", plugin.version.as_ref(), 100),
                    ("description", plugin.description.as_ref(), SESSION_PROFILE_DESCRIPTION_MAX),
                ] {
                    let Some(value) = value else { continue };
                    if str16::trim(value).is_empty() || str16::len(value) > max || (field != "description" && has_control_chars(value)) {
                        return Err(errors::invalid_item(format!("plugin.{field} must be a non-empty string of at most {max} characters.")).into());
                    }
                }
                let clash = state.file.items.iter().filter_map(SessionProfileItemEntry::record).any(|other| {
                    other.id != id
                        && other.plugin().is_some_and(|other| other.marketplace == plugin.marketplace)
                        && other.name == plugin.name
                        && scopes_overlap(&other.agents, &agents)
                });
                if clash {
                    return Err(errors::item_exists("plugin", &plugin.name).into());
                }
                if existing.is_none() {
                    let cache_dir = layout.plugin_cache_dir(id);
                    make_dir(&cache_dir).await?;
                    state.rollback.push(Undo::Remove(cache_dir));
                }
                let previous = existing.and_then(SessionProfileItemRecord::plugin);
                record.name = plugin.name;
                record.description = plugin.description;
                record.body = SessionProfileItemRecordBody::Plugin {
                    plugin: SessionProfilePluginRecord {
                        marketplace: plugin.marketplace,
                        version: plugin.version,
                        source: previous.and_then(|previous| previous.source.clone()),
                        extra: previous.map(|previous| previous.extra.clone()).unwrap_or_default(),
                        key_order: order_without(previous.map(|previous| &previous.key_order), &["marketplace", "version"]),
                    },
                };
            }
        }
        Ok(record)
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

/// The key order of `{ ...without(record, gone), … }`.
fn order_without(record: Option<&rt::KeyOrder>, gone: &[&str]) -> rt::KeyOrder {
    record.map(|order| order.without(gone)).unwrap_or_default()
}

/// Orquester owns this profile (`manifest.managed`): hidden from users, edited only by [`SessionProfileStore::ensure_managed`].
pub fn is_managed(manifest: &SessionProfileManifestRecord) -> bool {
    manifest.managed.as_deref().is_some_and(|managed| !managed.is_empty())
}

fn delete_it_instead(item_id: &str) -> rt::Error {
    errors::invalid_item(format!("Item \"{item_id}\" could not be read; delete it instead.")).into()
}

/// The instructions brought by an import: replace them, or append below the profile's own. Undone on a failed mutation.
async fn import_instructions(state: &mut MutationState, input: &SessionProfileImportInstructions) -> rt::Result<()> {
    let path = state.layout.instructions.clone();
    let current = state.keep_for_rollback(&path).await?.filter(|current| !str16::trim(current).is_empty());
    let next = match current {
        Some(current) if input.mode != SessionProfileInstructionsMode::Replace => {
            if str16::trim(&input.text).is_empty() {
                current
            } else {
                format!("{}\n\n{}", str16::trim_end(&current), input.text)
            }
        }
        _ => input.text.clone(),
    };
    write_instructions_file(&path, &next).await
}

/// The profile's readable items an imported one clashes with (see [`SessionProfileImportConflictPolicy`]).
fn clashing(file: &SessionProfileManifestFile, entry: &SessionProfileImportEntry, name: &str, agents: &SessionProfileScopeRecord) -> Vec<String> {
    let clashes = file.items.iter().filter_map(SessionProfileItemEntry::record).filter(|record| {
        if record.kind().as_str() != entry.kind().as_str() || !scopes_overlap(&record.agents, agents) {
            return false;
        }
        match (entry, record.hook()) {
            (SessionProfileImportEntry::Hook { hook, .. }, Some(stored)) => {
                stored.event == hook.event
                    && stored.matcher.as_deref().unwrap_or_default() == hook.matcher.as_deref().unwrap_or_default()
                    && stored.command == hook.command
            }
            _ => record.name == name,
        }
    });
    clashes.map(|record| record.id.clone()).collect()
}

/// `name-2`, `name-3`…: the first the kind's name rule accepts and no overlapping item has. `kind` is an MCP server, a skill or a command.
fn free_name(
    file: &SessionProfileManifestFile,
    kind: SessionProfileItemKind,
    name: &str,
    agents: &SessionProfileScopeRecord,
) -> rt::Result<String> {
    let valid = match kind {
        SessionProfileItemKind::Mcp => is_valid_mcp_server_name,
        SessionProfileItemKind::Skill => is_valid_skill_name,
        _ => is_valid_command_name,
    };
    let taken = |candidate: &str| {
        file.items.iter().filter_map(SessionProfileItemEntry::record).any(|record| {
            record.kind().as_str() == kind.as_str() && record.name == candidate && scopes_overlap(&record.agents, agents)
        })
    };
    for n in 2..10_000 {
        let suffix = format!("-{n}");
        let candidate = format!("{}{suffix}", str16::slice(name, 0, (64 - suffix.len() as i64).max(1)));
        if valid(&candidate) && !taken(&candidate) {
            return Ok(candidate);
        }
    }
    Err(errors::item_exists(kind_word(kind), name).into())
}

/// MCP servers, skills and commands: one name per kind among items whose agent scopes overlap.
fn assert_unique(
    file: &SessionProfileManifestFile,
    kind: SessionProfileItemKind,
    name: &str,
    agents: &SessionProfileScopeRecord,
    except_id: &str,
) -> rt::Result<()> {
    let clash = file.items.iter().filter_map(SessionProfileItemEntry::record).any(|record| {
        record.id != except_id && record.kind().as_str() == kind.as_str() && record.name == name && scopes_overlap(&record.agents, agents)
    });
    if clash { Err(errors::item_exists(kind_word(kind), name).into()) } else { Ok(()) }
}

// Field validation

fn kind_word(kind: SessionProfileItemKind) -> &'static str {
    match kind {
        SessionProfileItemKind::Skill => "skill",
        SessionProfileItemKind::Command => "command",
        SessionProfileItemKind::Mcp => "MCP server",
        SessionProfileItemKind::Hook => "hook",
        SessionProfileItemKind::Plugin => "plugin",
    }
}

fn import_scope(entry: &SessionProfileImportEntry) -> SessionProfileScopeRecord {
    match entry {
        SessionProfileImportEntry::Hook { agent, .. } | SessionProfileImportEntry::Plugin { agent, .. } => {
            SessionProfileScopeRecord::Agents(vec![agent.clone()])
        }
        SessionProfileImportEntry::Skill { agents, .. }
        | SessionProfileImportEntry::Command { agents, .. }
        | SessionProfileImportEntry::Mcp { agents, .. } => agents.clone(),
    }
}

fn import_name(entry: &SessionProfileImportEntry) -> String {
    match entry {
        SessionProfileImportEntry::Mcp { server, .. } => server.name.clone(),
        SessionProfileImportEntry::Hook { name, hook, .. } => {
            let name = name.as_deref().map(str16::trim).filter(|name| !name.is_empty());
            name.unwrap_or(&hook.event).to_owned()
        }
        SessionProfileImportEntry::Plugin { plugin, .. } => plugin.name.clone(),
        SessionProfileImportEntry::Skill { name, .. } | SessionProfileImportEntry::Command { name, .. } => name.clone(),
    }
}

fn profile_name(raw: &str) -> rt::Result<String> {
    let name = str16::trim(raw);
    if name.is_empty() || str16::len(name) > SESSION_PROFILE_NAME_MAX || has_control_chars(name) {
        return Err(errors::invalid_name(format!("A profile name is one line of 1 to {SESSION_PROFILE_NAME_MAX} characters.")).into());
    }
    Ok(name.to_owned())
}

fn profile_description(raw: String) -> rt::Result<String> {
    if str16::len(&raw) > SESSION_PROFILE_DESCRIPTION_MAX {
        return Err(errors::invalid(format!("The description is longer than {SESSION_PROFILE_DESCRIPTION_MAX} characters.")).into());
    }
    Ok(raw)
}

fn icon_field(raw: Option<String>) -> rt::Result<Option<String>> {
    let Some(icon) = raw.filter(|icon| !icon.is_empty()) else { return Ok(None) };
    if str16::len(&icon) > SESSION_PROFILE_ICON_MAX || has_control_chars(&icon) {
        return Err(errors::invalid(format!("The icon is one line of at most {SESSION_PROFILE_ICON_MAX} characters.")).into());
    }
    Ok(Some(icon))
}

/// `record` with `draft` applied: only the named fields (and agents) change; unknown keys survive.
fn merge_settings(record: SessionProfileSettingsRecord, draft: Option<SessionProfileSettingsDraft>) -> rt::Result<SessionProfileSettingsRecord> {
    let Some(draft) = draft else { return Ok(record) };
    let mut next = record;
    if let Some(agents) = draft.hide_builtin_skills {
        // Raw in the record (a newer build's shape is kept); one that is not an object is replaced.
        let mut hide = match next.hide_builtin_skills.take() {
            Some(Value::Object(current)) => current,
            _ => Map::new(),
        };
        hide.extend(agents.into_iter().map(|(agent, value)| (agent.as_str().to_owned(), value.into())));
        next.hide_builtin_skills = Some(Value::Object(hide));
    }
    if let Some(keep) = draft.claude_workflow_tool {
        next.claude_workflow_tool = Some(keep.into());
    }
    if let Some(ids) = draft.knowledge_collections {
        next.knowledge_collections = Some(knowledge_collection_ids(ids)?);
    }
    if let Some(ids) = draft.knowledge_graphs {
        next.knowledge_graphs = Some(knowledge_graph_ids(ids)?);
    }
    Ok(next)
}

/// Knowledge Graph: the graph ids a profile selects whole, checked and deduplicated like [`knowledge_collection_ids`].
fn knowledge_graph_ids(ids: Vec<String>) -> rt::Result<Value> {
    let unique: IndexSet<String> = ids.into_iter().collect();
    if unique.len() > SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX {
        let message = format!("settings.knowledgeGraphs names more than {SESSION_PROFILE_KNOWLEDGE_GRAPHS_MAX} graphs.");
        return Err(errors::invalid(message).into());
    }
    if !unique.iter().all(|id| SESSION_PROFILE_KNOWLEDGE_COLLECTION_ID_PATTERN.test(id)) {
        return Err(errors::invalid("settings.knowledgeGraphs holds a value that is not a graph id.").into());
    }
    Ok(unique.into_iter().collect())
}

/// Knowledge Graph: a profile's ticked collection ids, checked and deduplicated (order kept). Ids are never checked against the collections that
/// exist: a collection deleted later stays listed and is ignored (`resolve_session_profile_settings`), and an export carries ids from its server.
fn knowledge_collection_ids(ids: Vec<String>) -> rt::Result<Value> {
    let unique: IndexSet<String> = ids.into_iter().collect();
    if unique.len() > SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX {
        let message = format!("settings.knowledgeCollections names more than {SESSION_PROFILE_KNOWLEDGE_COLLECTIONS_MAX} collections.");
        return Err(errors::invalid(message).into());
    }
    if !unique.iter().all(|id| SESSION_PROFILE_KNOWLEDGE_COLLECTION_ID_PATTERN.test(id)) {
        return Err(errors::invalid("settings.knowledgeCollections holds a value that is not a collection id.").into());
    }
    Ok(unique.into_iter().collect())
}

fn validate_mcp_draft(draft: &McpServerDraft) -> rt::Result<()> {
    if !is_valid_mcp_server_name(&draft.name) {
        let message = format!(
            "\"{}\" is not a valid MCP server name: start with a letter or \"_\", then letters, digits, \"_\" or \"-\", not ending in \"_\".",
            draft.name
        );
        return Err(errors::invalid_name(message).into());
    }
    let blank = |value: &Option<String>| value.as_deref().is_none_or(|value| str16::trim(value).is_empty());
    match draft.transport {
        McpTransport::Stdio => {
            if blank(&draft.command) {
                return Err(errors::invalid_item("A stdio MCP server needs a command.").into());
            }
            if draft.url.is_some() || draft.headers.is_some() {
                return Err(errors::invalid_item("url and headers are only for http and sse servers.").into());
            }
        }
        McpTransport::Http | McpTransport::Sse => {
            if blank(&draft.url) {
                return Err(errors::invalid_item(format!("A {} MCP server needs a url.", draft.transport)).into());
            }
            if draft.command.is_some() || draft.args.is_some() || draft.cwd.is_some() || draft.env.is_some() {
                return Err(errors::invalid_item("command, args, cwd and env are only for stdio servers.").into());
            }
        }
    }
    Ok(())
}

/// A name every JS object has: TS's `key in values` finds it in an empty one, so a secret of that name is refused.
fn is_inherited_key(key: &str) -> bool {
    matches!(
        key,
        "constructor"
            | "__defineGetter__"
            | "__defineSetter__"
            | "hasOwnProperty"
            | "__lookupGetter__"
            | "__lookupSetter__"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toString"
            | "valueOf"
            | "__proto__"
            | "toLocaleString"
    )
}

/// The keys (in order) and values a secret draft leaves (`None`: no key); `keep` needs a stored value. Never quotes a value.
fn apply_secret_drafts(
    drafts: Option<Vec<SecretEntryDraft>>,
    current: Option<&IndexMap<String, String>>,
    field: &str,
) -> rt::Result<Option<IndexMap<String, String>>> {
    let mut values = IndexMap::new();
    for entry in drafts.unwrap_or_default() {
        let key = entry.key().to_owned();
        if key.is_empty() || has_control_chars(&key) || str16::len(&key) > 256 {
            return Err(errors::invalid_item(format!("{field} has an invalid key.")).into());
        }
        if values.contains_key(&key) || is_inherited_key(&key) {
            return Err(errors::invalid_item(format!("{field} names the key \"{key}\" twice.")).into());
        }
        let value = match entry {
            SecretEntryDraft::Value { value, .. } => value,
            SecretEntryDraft::Keep { .. } => match current.and_then(|current| current.get(&key)) {
                Some(kept) => kept.clone(),
                None => return Err(errors::invalid_item(format!("{field} {key}: there is no stored value to keep; enter one.")).into()),
            },
        };
        values.insert(key, value);
    }
    Ok(Some(values).filter(|values| !values.is_empty()))
}

fn validate_hook_draft(draft: &HookDraft, agent: &str) -> rt::Result<()> {
    let events = SessionProfileAgentId::from_name(agent).map_or(&[][..], |agent| PROFILE_HOOK_EVENTS[agent]);
    if !events.contains(&draft.event.as_str()) {
        let message = format!("\"{}\" is not a hook event of {agent}; use one of {}.", draft.event, events.join(", "));
        return Err(errors::invalid_item(message).into());
    }
    if str16::trim(&draft.command).is_empty() {
        return Err(errors::invalid_item("A hook needs a command.").into());
    }
    if draft.timeout_sec.is_some_and(|timeout| !(timeout.is_finite() && timeout > 0.0)) {
        return Err(errors::invalid_item("timeoutSec must be a positive number of seconds.").into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
