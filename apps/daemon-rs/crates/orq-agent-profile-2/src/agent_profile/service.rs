//! Port of apps/daemon/src/agent-profile/service.ts
//!
//! The agent profile service: the one door every route goes through to each agent's [`ProfileAdapter`]. Adapters own the formats;
//! this owns everything around them.
//!
//! Invariants:
//! - **One mutation queue per agent.** Every write runs in its agent's promise chain, so two writes to one agent never interleave and an
//!   adapter never sees two of its own mutations at once. A failing op does not break the chain. Writes to different agents run in parallel.
//!   Reads (`snapshot`, `read_item`, `read_instructions`, `list_marketplace_plugins`, `overview`) do not queue: adapters read from disk and
//!   tolerate a concurrent write.
//! - **Checks before any adapter call:** no adapter or a CLI the registry does not find is 404 `AGENT_NOT_INSTALLED`; a kind the agent does
//!   not have (or cannot create) is 400 `KIND_NOT_SUPPORTED`; names follow the shared per-kind rules. An unknown agent (404 `UNKNOWN_AGENT`)
//!   is refused by the routes: [`AgentProfileAgentId`] cannot hold one. Per-item revisions (409 `PROFILE_CONFLICT`) are the adapter's.
//! - **Every mutation answers the fresh snapshot** read inside the same queue slot, right after the write (a copy answers the TARGET's), then
//!   emits `changed` if the snapshot revision moved and calls `after_write(agent)` fire-and-forget. A mutation that fails re-reads the
//!   snapshot too (it may have written part of its work) and calls `after_write` when it moved.
//! - **`changed` is deduped per agent**: it is emitted only when the snapshot revision differs from the last one noted, whether a mutation, a
//!   read or the file watcher computed it. Revisions computed out of order (a slow read that started before a faster, later one) are dropped,
//!   never noted.
//! - **Change detection is best-effort**: `fs::watch` on the realpath of every `watch_paths()` entry (a missing path: its nearest
//!   existing ancestor), debounced per agent; every debounced check re-arms the watchers first (an atomic replace leaves a file watch on a
//!   dead inode, a missing path may exist now). A watcher error closes that agent's watchers; the next `snapshot()` re-arms them. Nothing runs
//!   after `stop()`.
//! - **Portable items carry real secret values** and are never logged; a skill directory a copy exports or converts is removed once the copy
//!   finishes.
//!
//! A mutation whose turn in the queue has come runs to its end even if its caller's future is dropped (the queue slot is an `rt::spawn`).
use super::daemon_mcp::McpCandidate;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_1::agent_profile::convert::ProfileConverter;
use orq_agent_profile_1::agent_profile::import::{ProfileImportTake, ProfileImports};
use orq_agent_profile_1::agent_profile::preview_reads::{
    InstalledPluginRead, plugin_provides_of, read_git_commit, read_installed_plugin, read_preview_tree,
};
use orq_agent_profile_adapters_2::agent_profile::adapters::claude::plugins::plugin_name;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    AdapterMutationResult, AdapterSnapshot, AgentHomes, KeepBothRequest, KeepBothTaken, PluginSource, PluginSourceLocation, PortableItem, ProfileAdapter,
};
use orq_agent_profile_infra_1::agent_profile::errors::{AgentProfileError, profile_errors};
use orq_agent_profile_infra_2::agent_profile::infra::{
    Frontmatter, FrontmatterYamlOptions, assert_command_name, assert_mcp_server_name, assert_skill_name, content_hash, parse_item_id,
    parse_markdown_document, serialize_markdown_document,
};
use orq_api_5::api_pkg::{
    AGENT_PROFILE_AGENT_LABELS, AGENT_PROFILE_AGENTS, AGENT_PROFILE_CHANNEL, AGENT_PROFILE_CREATABLE_KINDS, AGENT_PROFILE_KINDS, AgentProfileAgentId,
    AgentProfileAgentSummary, AgentProfileChangedPayload, AgentProfileErrorCode, AgentProfileOverviewResponse, AgentProfileSnapshot, MCP_TRANSPORTS,
    MarketplacePluginEntry, McpTransport, PROFILE_COPYABLE_KINDS, PROFILE_ITEM_KIND_LABELS, ProfileConflictPolicy, ProfileCopyPreviewResponse,
    ProfileCopyableKind, ProfileDocumentKind, ProfileImportDetailResponse, ProfileImportScanResponse, ProfileInstructionsInfo,
    ProfileInstructionsResponse, ProfileItem, ProfileItemDetail, ProfileItemDraft, ProfileItemFilesResponse, ProfileItemKind, ProfileMutationResponse,
    ProfilePluginPreviewResponse, ProfilePluginPreviewSource, ProfilePluginProvides, ProfilePreviewFile, ProfilePreviewTree, ProfileTakenNames,
};
use orq_root_1::keyed_queue::KeyedQueue;
use orq_root_3::broadcaster::EventPublisher;
use orq_session_profiles_2::session_profiles::imports::SessionProfileGlobalConfig;
use rt::console::Logger;
use rt::date::Date;
use rt::events::Emitter;
use rt::fs::{RmOptions, WatchOptions};
use rt::json::{Map, Value};
use rt::time::{Timer, set_timeout};
use rt::{Deferred, LocalBoxFuture, Promise, path, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// What the registry knows about an agent's CLI.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AgentInstallInfo {
    pub installed: bool,
    pub version: Option<String>,
}

/// An open watch; `close()` is idempotent.
pub trait ProfileWatchHandle {
    /// Stops the watch: no callback runs afterwards.
    fn close(&self);
}
impl ProfileWatchHandle for rt::fs::FsWatcher {
    fn close(&self) {
        rt::fs::FsWatcher::close(self);
    }
}

/// `watch(path, on_change, on_error)`: starts watching one existing path (already a realpath). `on_change` fires for any event on it;
/// `on_error` when the watch breaks. May fail at once (ENOSPC: out of inotify watches). Defaults to `fs::watch`; a watch never keeps the
/// daemon alive.
pub type ProfileWatchFn = Rc<dyn Fn(&str, Rc<dyn Fn()>, Rc<dyn Fn(&rt::Error)>) -> rt::Result<Rc<dyn ProfileWatchHandle>>>;

/// Built with [`AgentProfileServiceOptions::new`], then the optional fields by struct update.
#[derive(Clone)]
pub struct AgentProfileServiceOptions {
    /// The adapters that exist; an agent without one reads as not installed.
    pub adapters: IndexMap<AgentProfileAgentId, Rc<dyn ProfileAdapter>>,
    /// Read per call (an install from Settings → Agents flips it at runtime).
    pub agent_info: Rc<dyn Fn(AgentProfileAgentId) -> AgentInstallInfo>,
    /// For the instruction file path a not-installed agent's empty snapshot names.
    pub homes: Option<AgentHomes>,
    pub converter: ProfileConverter,
    /// The import scanner; absent → every import answers 503.
    pub imports: Option<Rc<dyn ProfileImports>>,
    /// Called after every write to `agent` that succeeded, or failed after changing something, fire-and-forget: its
    /// error is logged and swallowed. The OpenCode server recycling hook.
    pub after_write: Option<Rc<dyn Fn(AgentProfileAgentId) -> LocalBoxFuture<'static, rt::Result<()>>>>,
    /// Default: `rt::console::console()`.
    pub logger: Option<Rc<dyn Logger>>,
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// Injected by tests; defaults to `fs::watch`.
    pub watch: Option<ProfileWatchFn>,
    /// Injected by tests; defaults to `fs::realpath`.
    pub realpath: Option<Rc<dyn Fn(String) -> LocalBoxFuture<'static, rt::Result<String>>>>,
    /// The change-detection debounce per agent (500 ms).
    pub debounce_ms: Option<i64>,
}
impl AgentProfileServiceOptions {
    /// The required options; everything else absent.
    pub fn new(
        adapters: IndexMap<AgentProfileAgentId, Rc<dyn ProfileAdapter>>,
        agent_info: Rc<dyn Fn(AgentProfileAgentId) -> AgentInstallInfo>,
        converter: ProfileConverter,
    ) -> Self {
        Self {
            adapters,
            agent_info,
            homes: None,
            converter,
            imports: None,
            after_write: None,
            logger: None,
            now: None,
            watch: None,
            realpath: None,
            debounce_ms: None,
        }
    }
}

/// [`AgentProfileService::import_detail`]'s `order`: for keep-both, the picks in order and the names an earlier change of the batch takes.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ImportDetailOrder {
    pub picks: Option<Vec<String>>,
    pub taken: Option<ProfileTakenNames>,
}

/// [`AgentProfileService::lifecycle`]: TS's `EventEmitter`, one emitter per event.
#[derive(Clone, Default)]
pub struct AgentProfileLifecycle {
    /// The agent's snapshot revision moved.
    pub changed: Emitter<AgentProfileChangedPayload>,
    /// `{agent}` after every debounced watcher check, whether or not the snapshot moved (a runtime setting such as the model is not in the
    /// snapshot; Agent Profiles re-prepare on it).
    pub files_changed: Emitter<AgentProfileAgentId>,
}

/// Per-agent watcher state.
#[derive(Default)]
struct WatchState {
    handles: Vec<Rc<dyn ProfileWatchHandle>>,
    /// True while `handles` are live and have not errored.
    armed: bool,
    /// The in-flight (re-)arm, shared by concurrent callers.
    arming: Option<Promise<()>>,
    timer: Option<Timer>,
}

/// The last revision noted for an agent, with the sequence number of the read that produced it.
struct NotedRevision {
    revision: String,
    seq: i64,
}

/// What made a snapshot be read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RevisionCause {
    Read,
    Watch,
    Mutation,
}

const DEFAULT_DEBOUNCE_MS: i64 = 500;

fn default_watch(path: &str, on_change: Rc<dyn Fn()>, on_error: Rc<dyn Fn(&rt::Error)>) -> rt::Result<Rc<dyn ProfileWatchHandle>> {
    let watcher = rt::fs::watch(path, WatchOptions::default(), move |_| on_change())?;
    watcher.on_error(move |error| on_error(error));
    Ok(Rc::new(watcher))
}

/// The service. Its methods take `&self`; the clone of the `Rc` that queued work and watchers need comes from `me`.
pub struct AgentProfileService {
    me: Weak<AgentProfileService>,
    pub lifecycle: AgentProfileLifecycle,
    adapters: IndexMap<AgentProfileAgentId, Rc<dyn ProfileAdapter>>,
    agent_info: Rc<dyn Fn(AgentProfileAgentId) -> AgentInstallInfo>,
    homes: Option<AgentHomes>,
    converter: ProfileConverter,
    imports: Option<Rc<dyn ProfileImports>>,
    after_write: Option<Rc<dyn Fn(AgentProfileAgentId) -> LocalBoxFuture<'static, rt::Result<()>>>>,
    logger: Rc<dyn Logger>,
    now: Rc<dyn Fn() -> Date>,
    watch: ProfileWatchFn,
    realpath: Rc<dyn Fn(String) -> LocalBoxFuture<'static, rt::Result<String>>>,
    debounce_ms: i64,
    /// One mutation at a time per agent; a failure does not block the next.
    queue: KeyedQueue,
    revisions: RefCell<IndexMap<AgentProfileAgentId, NotedRevision>>,
    watches: RefCell<IndexMap<AgentProfileAgentId, WatchState>>,
    /// Increments at the START of every snapshot read, so reads can be ordered by when they began.
    read_seq: Cell<i64>,
    started: Cell<bool>,
    stopped: Cell<bool>,
}

impl AgentProfileService {
    /// `new AgentProfileService(options)`. Nothing is watched before [`start`](Self::start).
    pub fn new(options: AgentProfileServiceOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            lifecycle: AgentProfileLifecycle::default(),
            adapters: options.adapters,
            agent_info: options.agent_info,
            homes: options.homes,
            converter: options.converter,
            imports: options.imports,
            after_write: options.after_write,
            logger: options.logger.unwrap_or_else(rt::console::console),
            now: options.now.unwrap_or_else(|| Rc::new(Date::now)),
            watch: options.watch.unwrap_or_else(|| Rc::new(default_watch)),
            realpath: options.realpath.unwrap_or_else(|| Rc::new(|path| Box::pin(async move { rt::fs::realpath(&path).await }))),
            debounce_ms: options.debounce_ms.unwrap_or(DEFAULT_DEBOUNCE_MS),
            queue: KeyedQueue::default(),
            revisions: RefCell::default(),
            watches: RefCell::default(),
            read_seq: Cell::new(0),
            started: Cell::new(false),
            stopped: Cell::new(false),
        })
    }

    // --- Lifecycle ---

    /// Arms change detection for every installed agent. Idempotent; a no-op after `stop()`.
    pub fn start(&self) {
        if self.started.get() || self.stopped.get() {
            return;
        }
        self.started.set(true);
        for agent in AGENT_PROFILE_AGENTS {
            self.arm(*agent, false).detach();
        }
    }

    /// Closes every watcher and pending debounce timer, then every adapter's long-lived resources. In-flight mutations are not awaited (a CLI
    /// call may run to its own deadline; the daemon's stop backstop bounds shutdown). Idempotent; a failed close is logged.
    pub async fn stop(&self) {
        if self.stopped.get() {
            return;
        }
        self.stopped.set(true);
        let mut closing = Vec::new();
        for state in self.watches.borrow_mut().values_mut() {
            if let Some(timer) = state.timer.take() {
                timer.clear();
            }
            closing.append(&mut state.handles);
            state.armed = false;
        }
        close_all(&closing);
        rt::promise::all_settled(self.adapters.values().cloned().map(|adapter| {
            let logger = self.logger.clone();
            async move {
                if let Err(error) = adapter.close().await {
                    logger.warn(&format!("agent profile: closing the {} adapter failed: {}", adapter.agent(), error.message()));
                }
            }
        }))
        .await;
    }

    // --- Reads (not queued) ---

    /// The agent's snapshot read from disk now. A not-installed agent (or one with no adapter) answers an empty snapshot with
    /// `installed: false` rather than failing, so the panel can say so.
    pub async fn snapshot(&self, agent: AgentProfileAgentId) -> rt::Result<AgentProfileSnapshot> {
        let snapshot = self.read_snapshot(agent, RevisionCause::Read).await?;
        // A watcher that errored (or an agent installed since `start()`) is re-armed lazily here.
        if snapshot.installed && !self.watches.borrow_mut().entry(agent).or_default().armed {
            self.arm(agent, false).detach();
        }
        Ok(snapshot)
    }

    /// Counts per kind per agent; one failing adapter reads as `counts: {}` (logged), never fails the whole.
    pub async fn overview(&self) -> AgentProfileOverviewResponse {
        let agents = rt::promise::all_settled(AGENT_PROFILE_AGENTS.iter().map(|&agent| {
            let me = self.rc();
            async move {
                match me.snapshot(agent).await {
                    Ok(snapshot) => {
                        let mut counts: IndexMap<ProfileItemKind, i64> = IndexMap::new();
                        for item in &snapshot.items {
                            *counts.entry(item.kind).or_default() += 1;
                        }
                        AgentProfileAgentSummary { agent, installed: snapshot.installed, version: snapshot.version, counts }
                    }
                    Err(error) => {
                        me.logger.warn(&format!("agent profile: reading {} for the overview failed: {}", label(agent), error.message()));
                        let info = (me.agent_info)(agent);
                        AgentProfileAgentSummary { agent, installed: info.installed, version: info.version, counts: IndexMap::new() }
                    }
                }
            }
        }))
        .await;
        AgentProfileOverviewResponse { agents }
    }

    /// The editable detail of one item (secrets masked).
    pub async fn read_item(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<ProfileItemDetail> {
        self.installed_adapter(agent)?.read_item(id).await
    }

    /// The agent's global instruction file.
    pub async fn read_instructions(&self, agent: AgentProfileAgentId) -> rt::Result<ProfileInstructionsResponse> {
        self.installed_adapter(agent)?.read_instructions().await
    }

    /// The plugins a marketplace offers.
    pub async fn list_marketplace_plugins(&self, agent: AgentProfileAgentId, marketplace: &str) -> rt::Result<Vec<MarketplacePluginEntry>> {
        let adapter = self.installed_adapter(agent)?;
        let plugins = if has_marketplaces(agent) { adapter.list_marketplace_plugins(marketplace) } else { None };
        match plugins {
            Some(plugins) => plugins.await,
            None => Err(no_marketplaces(agent)),
        }
    }

    // --- Approval-card reads ---

    /// A skill's, command's or installed plugin's files in full, with hashes, and the item's revision now; a plugin's `provides` too.
    pub async fn item_files(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<ProfileItemFilesResponse> {
        self.installed_adapter(agent)?;
        let item = self.snapshot(agent).await?.items.into_iter().find(|entry| entry.id == id).ok_or_else(|| profile_errors::not_found(id))?;
        let readable = matches!(item.kind, ProfileItemKind::Skill | ProfileItemKind::Command | ProfileItemKind::Plugin);
        let Some(path) = item.path.clone().filter(|_| readable) else {
            return Err(profile_errors::invalid("Only a skill's, a command's or an installed plugin's files can be read.").into());
        };
        let head = ProfileItemFilesResponse { item_id: id.to_owned(), revision: item.revision.clone(), ..Default::default() };
        if item.kind == ProfileItemKind::Plugin {
            let entry = self.catalogue_entry(agent, &item).await;
            // Codex reports the unversioned cache directory; the files are in its version directory.
            let version = item.meta.as_ref().and_then(|meta| meta.get("version"));
            let InstalledPluginRead { mut tree, provides, unreadable } = read_installed_plugin(&path, version.map(String::as_str), entry.as_ref()).await;
            if provides.is_none() {
                // A plugin that is one file goes by its own name: the stash keeps it as `payload`.
                tree.files.iter_mut().for_each(|file| file.path.clone_from(&item.name));
            }
            return Ok(ProfileItemFilesResponse { tree, provides, unreadable, ..head });
        }
        let tree = read_preview_tree(&path).await.map_err(|error| profile_errors::unreadable(&path, error.message()))?;
        Ok(ProfileItemFilesResponse { tree, ..head })
    }

    /// What the catalogue entry of an installed Claude plugin declares of it ([`PluginSourceLocation::entry`]): Claude reads it from the
    /// marketplace's checkout, not from the installed files. `None` when its marketplace cannot be read or lists it no more.
    async fn catalogue_entry(&self, agent: AgentProfileAgentId, item: &ProfileItem) -> Option<Map<String, Value>> {
        let marketplace = item.meta.as_ref()?.get("marketplace").filter(|marketplace| !marketplace.is_empty())?;
        if agent != AgentProfileAgentId::Claude {
            return None;
        }
        self.plugin_source(agent, marketplace, plugin_name(item)).await.ok()?.entry
    }

    /// An open import scan in full (its source, commit and every candidate's files). TS defaults: `Fail`, an empty order.
    pub async fn import_detail(
        &self,
        agent: AgentProfileAgentId,
        import_id: &str,
        on_conflict: ProfileConflictPolicy,
        order: ImportDetailOrder,
    ) -> rt::Result<ProfileImportDetailResponse> {
        self.installed_adapter(agent)?;
        let imports = self.require_imports()?;
        let Some(detail) = imports.inspect(agent, import_id) else {
            return Err(AgentProfileError::new(503, AgentProfileErrorCode::AgentProfileError, "Imports cannot be inspected.").into());
        };
        let mut detail = detail.await?;
        if on_conflict != ProfileConflictPolicy::KeepBoth {
            return Ok(detail);
        }
        // keep-both: each pick as the import will write it, in pick order, one after another (as `take` and the adapter's imports do), so a
        // name an earlier pick takes is taken for the next; its `SKILL.md` carrying the name (as every adapter's import aligns it). Only the
        // picks are named (an unpicked candidate's name is never asked, so never refused), all in one adapter call (its state read once).
        let by_ref: IndexMap<&str, KeepBothRequest> = detail
            .candidates
            .iter()
            .map(|candidate| {
                let kind = match candidate.kind {
                    ProfileDocumentKind::Skill => ProfileCopyableKind::Skill,
                    ProfileDocumentKind::Command => ProfileCopyableKind::Command,
                };
                (candidate.r#ref.as_str(), KeepBothRequest { kind, name: candidate.name.clone() })
            })
            .collect();
        let refs: Vec<String> = match order.picks {
            Some(picks) => picks.into_iter().collect::<IndexSet<_>>().into_iter().filter(|pick| by_ref.contains_key(pick.as_str())).collect(),
            None => detail.candidates.iter().map(|candidate| candidate.r#ref.clone()).collect(),
        };
        let requests: Vec<KeepBothRequest> = refs.iter().filter_map(|pick| by_ref.get(pick.as_str()).cloned()).collect();
        let names = self.keep_both_names(agent, &requests, order.taken.as_ref()).await?;
        let written: IndexMap<String, String> = refs.into_iter().zip(names).collect();
        for candidate in &mut detail.candidates {
            let Some(name) = written.get(&candidate.r#ref) else { continue };
            // A skill's SKILL.md carries the name; a command's file is shown as the file it is written to.
            if candidate.kind == ProfileDocumentKind::Skill {
                candidate.tree.files = rename_skill_file(std::mem::take(&mut candidate.tree.files), name, agent)?;
            } else {
                let own = format!("{}.md", candidate.name);
                for file in candidate.tree.files.iter_mut().filter(|file| file.path == own) {
                    file.path = format!("{name}.md");
                }
            }
            candidate.written_name = Some(name.clone());
        }
        Ok(detail)
    }

    /// The name a keep-both create of this kind lands on, by the agent's own naming (`name` when free); `also_taken`: names an earlier change
    /// of the same batch writes first.
    pub async fn keep_both_name(
        &self,
        agent: AgentProfileAgentId,
        kind: ProfileCopyableKind,
        name: &str,
        also_taken: Option<&ProfileTakenNames>,
    ) -> rt::Result<String> {
        let names = self.keep_both_names(agent, &[KeepBothRequest { kind, name: name.to_owned() }], also_taken).await?;
        names.into_iter().next().ok_or_else(|| rt::Error::new("The agent named no keep-both copy."))
    }

    /// Several keep-both names in order, each counting the ones before it as taken ([`ProfileAdapter::keep_both_names`]).
    pub async fn keep_both_names(
        &self,
        agent: AgentProfileAgentId,
        requests: &[KeepBothRequest],
        also_taken: Option<&ProfileTakenNames>,
    ) -> rt::Result<Vec<String>> {
        let adapter = self.installed_adapter(agent)?;
        let taken = also_taken.map(|taken| {
            let names = |kind| taken.get(&kind).cloned().unwrap_or_default();
            KeepBothTaken { mcp: names(ProfileCopyableKind::Mcp), skill: names(ProfileCopyableKind::Skill), command: names(ProfileCopyableKind::Command) }
        });
        let Some(names) = adapter.keep_both_names(requests, taken.as_ref()) else {
            let message = format!("{} cannot name a keep-both copy ahead.", label(agent));
            return Err(AgentProfileError::new(503, AgentProfileErrorCode::AgentProfileError, message).into());
        };
        if requests.is_empty() { Ok(Vec::new()) } else { names.await }
    }

    /// An item as a copy to `to_agent` will write it: exported, converted (exactly as `copy` does), named by the target's own keep-both naming
    /// when asked, a skill's `SKILL.md` carrying that name. Nothing is written; the exported and converted copies are removed.
    pub async fn copy_preview(
        &self,
        from_agent: AgentProfileAgentId,
        id: &str,
        to_agent: AgentProfileAgentId,
        on_conflict: ProfileConflictPolicy,
        taken: Option<&ProfileTakenNames>,
    ) -> rt::Result<ProfileCopyPreviewResponse> {
        self.assert_copyable(from_agent, id, to_agent)?;
        let source = self.installed_adapter(from_agent)?;
        self.installed_adapter(to_agent)?;
        // Spawned: the exported copies are removed even if the caller's future is dropped.
        let (me, id, taken) = (self.rc(), id.to_owned(), taken.cloned());
        rt::spawn(async move {
            let item = me.snapshot(from_agent).await?.items.into_iter().find(|entry| entry.id == id).ok_or_else(|| profile_errors::not_found(&id))?;
            let exported = id.clone();
            let portable = me.queue.run(from_agent.as_str(), async move { source.export_item(&exported).await }).await?;
            let mut owned = vec![portable.clone()];
            let head = ProfileCopyPreviewResponse { item_id: id, revision: item.revision, ..Default::default() };
            let preview = me.preview_portable(&portable, from_agent, to_agent, on_conflict, taken.as_ref(), head, &mut owned).await;
            me.dispose_portable(&owned).await;
            preview
        })
        .await
    }

    /// A marketplace plugin before it is installed: its files, what it ships, the marketplace's commit.
    pub async fn plugin_preview(&self, agent: AgentProfileAgentId, marketplace: &str, plugin: &str) -> rt::Result<ProfilePluginPreviewResponse> {
        let adapter = self.installed_adapter(agent)?;
        if !has_marketplaces(agent) {
            return Err(no_marketplaces(agent));
        }
        let mut head = ProfilePluginPreviewResponse { marketplace: marketplace.to_owned(), plugin: plugin.to_owned(), ..Default::default() };
        let Some(location) = adapter.plugin_source(marketplace, plugin) else {
            let reason = format!("Orquester cannot read a {} plugin before it is installed.", label(agent));
            return Ok(ProfilePluginPreviewResponse { source: ProfilePluginPreviewSource::Unavailable { reason }, ..head });
        };
        let location = location.await?;
        if let Some(dir) = &location.marketplace_dir {
            head.commit = read_git_commit(dir).await;
        }
        head.version = location.version;
        let dir = match location.source {
            PluginSource::Remote { description, fetch } => {
                let fetch = fetch.as_ref().map(rt::json::to_value);
                let provides = plugin_provides_of(&ProfilePreviewTree { files: Vec::new(), complete: true }, location.entry.as_ref());
                return Ok(ProfilePluginPreviewResponse { source: ProfilePluginPreviewSource::Remote { description, fetch }, provides, ..head });
            }
            PluginSource::Local { dir } => dir,
        };
        // The commit pins the plugin only when its directory really lies in the checkout (realpaths).
        let inside = match &location.marketplace_dir {
            Some(root) => realpath_inside(root, &dir).await,
            None => false,
        };
        if !inside {
            head.outside_checkout = Some(true);
        }
        let tree = read_preview_tree(&dir).await.map_err(|error| profile_errors::unreadable(&dir, error.message()))?;
        let provides: ProfilePluginProvides = plugin_provides_of(&tree, location.entry.as_ref());
        Ok(ProfilePluginPreviewResponse { source: ProfilePluginPreviewSource::Local(tree), provides, ..head })
    }

    /// A copyable item lifted out of `agent` WITH real secret values (Agent Profiles' Import from Global copies it into a profile; Global is
    /// not changed). Runs in the agent's queue like a copy's export. A skill's `dir` is a temp copy the CALLER removes. Never serialize it.
    pub async fn export_item(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<PortableItem> {
        assert_id_copyable(id)?;
        let adapter = self.installed_adapter(agent)?;
        let id = id.to_owned();
        self.queue.run(agent.as_str(), async move { adapter.export_item(&id).await }).await
    }

    /// Where a marketplace plugin's files are before it is installed (read-only; [`ProfileAdapter::plugin_source`]).
    pub async fn plugin_source(&self, agent: AgentProfileAgentId, marketplace: &str, plugin: &str) -> rt::Result<PluginSourceLocation> {
        let adapter = self.installed_adapter(agent)?;
        let source = if has_marketplaces(agent) { adapter.plugin_source(marketplace, plugin) } else { None };
        match source {
            Some(source) => source.await,
            None => Err(no_marketplaces(agent)),
        }
    }

    /// An MCP item's current definition as a daemon-pointing candidate: REAL header/env values, for the daemon's own check only, never
    /// serialised or logged. `None` when `id` is not an MCP server's.
    pub async fn mcp_candidate(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<Option<McpCandidate>> {
        if !id.starts_with("mcp:") {
            return Ok(None);
        }
        let PortableItem::Mcp { server } = self.installed_adapter(agent)?.export_item(id).await? else { return Ok(None) };
        // Codex names its bearer by environment variable: `bearer_token_env_var`, the header → variable map `env_http_headers`, and the
        // passed-through `env_vars`.
        let names = |field: &str| -> Vec<String> {
            let text = |entry: &Value| entry.as_str().map(str::to_owned);
            match server.advanced.as_ref().and_then(|advanced| advanced.get(field)) {
                Some(Value::String(name)) => vec![name.clone()],
                Some(Value::Array(entries)) => entries.iter().filter_map(text).collect(),
                Some(Value::Object(entries)) => entries.values().filter_map(text).collect(),
                _ => Vec::new(),
            }
        };
        let env_refs = [names("bearer_token_env_var"), names("env_http_headers"), names("env_vars")].concat();
        let mut values: Vec<String> = server.headers.unwrap_or_default().into_values().collect();
        values.extend(server.env.unwrap_or_default().into_values());
        values.extend(server.args.unwrap_or_default());
        values.extend(server.command.filter(|command| !command.is_empty()));
        Ok(Some(McpCandidate { name: server.name, url: server.url, values, env_refs }))
    }

    // --- Mutations (queued per agent) ---

    /// Creates an item from a draft (the editor, a plugin or marketplace install). TS default: `Fail`.
    pub async fn create(
        &self,
        agent: AgentProfileAgentId,
        draft: ProfileItemDraft,
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse> {
        self.installed_adapter(agent)?;
        assert_can_create(agent, draft.kind())?;
        assert_draft_valid(agent, &draft)?;
        self.mutate(agent, move |adapter| async move { adapter.create(draft, on_conflict).await }).await
    }

    /// Imports the picked candidates of a scan. The import seam already produced items for this agent, so no conversion runs; what its own
    /// conversion changed comes first in the notes. `release()` is called whatever happens. TS default: `Fail`.
    pub async fn create_from_import(
        &self,
        agent: AgentProfileAgentId,
        import_id: &str,
        picks: &[String],
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse> {
        self.installed_adapter(agent)?;
        let imports = self.require_imports()?;
        // Spawned: a take is released even if the caller's future is dropped.
        let (me, import_id, picks) = (self.rc(), import_id.to_owned(), picks.to_vec());
        rt::spawn(async move {
            // `release()` never fails: the import seam logs a failed removal itself.
            let taken = imports.take(agent, &import_id, &picks).await?;
            let imported = me.import_items(agent, &taken, on_conflict).await;
            taken.release().await;
            imported
        })
        .await
    }

    /// Replaces an item's content; a plugin or a marketplace cannot be edited.
    pub async fn update(
        &self,
        agent: AgentProfileAgentId,
        id: &str,
        revision: &str,
        draft: ProfileItemDraft,
    ) -> rt::Result<ProfileMutationResponse> {
        self.installed_adapter(agent)?;
        let kind = draft.kind();
        if !AGENT_PROFILE_KINDS[agent].contains(&kind) {
            return Err(profile_errors::kind_not_supported(label(agent), kind.as_str()).into());
        }
        if matches!(kind, ProfileItemKind::Plugin | ProfileItemKind::Marketplace) {
            let message = format!("{} cannot be edited; remove it and install it again.", PROFILE_ITEM_KIND_LABELS[kind].many);
            return Err(AgentProfileError::new(400, AgentProfileErrorCode::KindNotSupported, message).into());
        }
        if let Some(id_kind) = kind_of_id(id).filter(|id_kind| *id_kind != kind) {
            return Err(profile_errors::invalid(format!("The draft is a {kind} but the item is a {id_kind}.")).into());
        }
        assert_draft_valid(agent, &draft)?;
        let (id, revision) = (id.to_owned(), revision.to_owned());
        self.mutate(agent, move |adapter| async move { adapter.update(&id, &revision, draft).await }).await
    }

    /// Turns an item on or off.
    pub async fn set_enabled(&self, agent: AgentProfileAgentId, id: &str, revision: &str, enabled: bool) -> rt::Result<ProfileMutationResponse> {
        let (id, revision) = (id.to_owned(), revision.to_owned());
        self.mutate(agent, move |adapter| async move { adapter.set_enabled(&id, &revision, enabled).await }).await
    }

    /// Deletes an item.
    pub async fn remove(&self, agent: AgentProfileAgentId, id: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        let (id, revision) = (id.to_owned(), revision.to_owned());
        self.mutate(agent, move |adapter| async move { adapter.remove(&id, &revision).await }).await
    }

    /// Codex hooks only.
    pub async fn trust(&self, agent: AgentProfileAgentId, id: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        let none = move || AgentProfileError::new(400, AgentProfileErrorCode::KindNotSupported, format!("{} has no hook trust to grant.", label(agent)));
        // Only asked whether it exists: the future is dropped unpolled.
        if self.installed_adapter(agent)?.trust(id, revision).is_none() {
            return Err(none().into());
        }
        let (id, revision) = (id.to_owned(), revision.to_owned());
        self.mutate(agent, move |adapter| async move {
            match adapter.trust(&id, &revision) {
                Some(trusted) => trusted.await,
                None => Err(none().into()),
            }
        })
        .await
    }

    /// Writes the global instruction file; revision `""`: the file must not exist yet.
    pub async fn write_instructions(&self, agent: AgentProfileAgentId, text: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        let (text, revision) = (text.to_owned(), revision.to_owned());
        self.mutate(agent, move |adapter| async move { adapter.write_instructions(&text, &revision).await }).await
    }

    /// Grok only: fold the dead `GROK.md` into `AGENTS.md`.
    pub async fn migrate_legacy_instructions(&self, agent: AgentProfileAgentId, revision: &str) -> rt::Result<ProfileMutationResponse> {
        let none = move || {
            let message = format!("{} has no legacy instruction file to migrate.", label(agent));
            AgentProfileError::new(400, AgentProfileErrorCode::KindNotSupported, message)
        };
        if self.installed_adapter(agent)?.migrate_legacy_instructions(revision).is_none() {
            return Err(none().into());
        }
        let revision = revision.to_owned();
        self.mutate(agent, move |adapter| async move {
            match adapter.migrate_legacy_instructions(&revision) {
                Some(migrated) => migrated.await,
                None => Err(none().into()),
            }
        })
        .await
    }

    /// Copies a copyable item from one agent to another. The export runs in the SOURCE's queue and the import in the TARGET's, one
    /// after the other, never nested, so two opposite copies cannot deadlock. The response is the target's; converter notes come first. Any
    /// skill directory the export or the conversion produced is removed afterwards. TS default: `Fail`.
    pub async fn copy(
        &self,
        from_agent: AgentProfileAgentId,
        id: &str,
        to_agent: AgentProfileAgentId,
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse> {
        self.assert_copyable(from_agent, id, to_agent)?;
        let source = self.installed_adapter(from_agent)?;
        self.installed_adapter(to_agent)?;

        // Spawned: the exported copies are removed even if the caller's future is dropped.
        let (me, id) = (self.rc(), id.to_owned());
        rt::spawn(async move {
            let portable = me.queue.run(from_agent.as_str(), async move { source.export_item(&id).await }).await?;
            let mut owned = vec![portable.clone()];
            let copied = me.import_converted(&portable, from_agent, to_agent, on_conflict, &mut owned).await;
            me.dispose_portable(&owned).await;
            copied
        })
        .await
    }

    // --- Imports ---

    /// Clones `url` and lists what it holds for `agent`.
    pub async fn scan_git(&self, agent: AgentProfileAgentId, url: &str) -> rt::Result<ProfileImportScanResponse> {
        self.installed_adapter(agent)?;
        self.require_imports()?.scan_git(agent, url).await
    }

    /// `file_path` stays the caller's: see [`ProfileImports::scan_upload`].
    pub async fn scan_upload(&self, agent: AgentProfileAgentId, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        self.installed_adapter(agent)?;
        self.require_imports()?.scan_upload(agent, name, file_path).await
    }

    /// Every refusal `scan_upload` would answer before looking at the file (not installed, no import seam): the upload route calls it BEFORE
    /// reading the body, so a refused upload is never streamed to disk.
    pub fn assert_can_scan_upload(&self, agent: AgentProfileAgentId) -> rt::Result<()> {
        self.installed_adapter(agent)?;
        self.require_imports()?;
        Ok(())
    }

    // --- Internals ---

    /// The `Rc` this service lives in ([`new`](Self::new) makes no other).
    fn rc(&self) -> Rc<Self> {
        self.me.upgrade().expect("the service is alive while it is borrowed")
    }

    fn require_imports(&self) -> rt::Result<Rc<dyn ProfileImports>> {
        let unavailable = || AgentProfileError::new(503, AgentProfileErrorCode::AgentProfileError, "Imports are not available yet.");
        Ok(self.imports.clone().ok_or_else(unavailable)?)
    }

    /// The adapter of an installed agent, or the 404 the route answers.
    fn installed_adapter(&self, agent: AgentProfileAgentId) -> rt::Result<Rc<dyn ProfileAdapter>> {
        match self.adapters.get(&agent) {
            Some(adapter) if (self.agent_info)(agent).installed => Ok(adapter.clone()),
            _ => Err(profile_errors::not_installed(label(agent)).into()),
        }
    }

    /// One queued write: the adapter call, `after_write`, then the fresh snapshot read in the same queue slot (so it shows exactly this
    /// write), which notes the revision and emits `changed` when it moved.
    async fn mutate<F>(&self, agent: AgentProfileAgentId, run: impl FnOnce(Rc<dyn ProfileAdapter>) -> F + 'static) -> rt::Result<ProfileMutationResponse>
    where
        F: Future<Output = rt::Result<AdapterMutationResult>> + 'static,
    {
        let adapter = self.installed_adapter(agent)?;
        let me = self.rc();
        self.queue.run(agent.as_str(), async move {
            let before = me.revisions.borrow().get(&agent).map(|noted| noted.revision.clone());
            let result = match run(adapter).await {
                Ok(result) => result,
                Err(error) => {
                    me.settle_failed_mutation(agent, before).await;
                    return Err(error);
                }
            };
            me.notify_after_write(agent);
            let snapshot = me.read_snapshot(agent, RevisionCause::Mutation).await?;
            Ok(ProfileMutationResponse { snapshot, item_ids: result.item_ids, notes: result.notes })
        })
        .await
    }

    /// A mutation that failed may still have written part of its work (the first items of a multi-item import, a hook written before its
    /// trust state): the snapshot is re-read in the same queue slot so a moved revision is announced, and `after_write` runs when it moved.
    async fn settle_failed_mutation(&self, agent: AgentProfileAgentId, before: Option<String>) {
        match self.read_snapshot(agent, RevisionCause::Mutation).await {
            Ok(snapshot) => {
                if before.is_some_and(|before| snapshot.revision != before) {
                    self.notify_after_write(agent);
                }
            }
            Err(error) => {
                self.logger.warn(&format!("agent profile: re-reading {} after a failed change failed: {}", label(agent), error.message()));
            }
        }
    }

    fn notify_after_write(&self, agent: AgentProfileAgentId) {
        let Some(hook) = self.after_write.clone() else { return };
        let logger = self.logger.clone();
        rt::spawn(async move {
            if let Err(error) = hook(agent).await {
                logger.warn(&format!("agent profile: the after-write hook for {} failed: {}", label(agent), error.message()));
            }
        })
        .detach();
    }

    async fn read_snapshot(&self, agent: AgentProfileAgentId, cause: RevisionCause) -> rt::Result<AgentProfileSnapshot> {
        let seq = self.read_seq.get() + 1;
        self.read_seq.set(seq);
        let info = (self.agent_info)(agent);
        let adapter = self.adapters.get(&agent).filter(|_| info.installed);
        let installed = adapter.is_some();
        let raw = match adapter {
            Some(adapter) => adapter.snapshot().await?,
            None => self.empty_adapter_snapshot(agent),
        };
        let version = info.version.filter(|_| installed);
        let snapshot = AgentProfileSnapshot {
            agent,
            installed,
            revision: snapshot_revision(installed, version.as_deref(), &raw),
            version,
            instructions: raw.instructions,
            items: raw.items,
            file_errors: raw.file_errors,
            read_at: (self.now)().to_iso_string()?,
        };
        self.note_revision(agent, &snapshot.revision, seq, cause);
        Ok(snapshot)
    }

    fn empty_adapter_snapshot(&self, agent: AgentProfileAgentId) -> AdapterSnapshot {
        let path = self.homes.as_ref().map(|homes| instructions_path_for(agent, homes)).unwrap_or_default();
        AdapterSnapshot { instructions: ProfileInstructionsInfo { path, ..Default::default() }, ..Default::default() }
    }

    /// Records `revision` as the agent's current one and emits `changed` when it moved. A result from a read that began before the one
    /// already noted is stale and dropped. The first revision seen by a plain read is a baseline (nobody can hold an older one); a watcher or
    /// a mutation announces even the first.
    fn note_revision(&self, agent: AgentProfileAgentId, revision: &str, seq: i64, cause: RevisionCause) {
        let known = {
            let mut revisions = self.revisions.borrow_mut();
            if revisions.get(&agent).is_some_and(|known| seq < known.seq) {
                return;
            }
            revisions.insert(agent, NotedRevision { revision: revision.to_owned(), seq })
        };
        match known {
            Some(known) if known.revision == revision => return,
            None if cause == RevisionCause::Read => return,
            _ => {}
        }
        self.lifecycle.changed.emit(&AgentProfileChangedPayload { agent, revision: revision.to_owned() });
    }

    /// What `copy` and `copy_preview` refuse before asking for an adapter.
    fn assert_copyable(&self, from_agent: AgentProfileAgentId, id: &str, to_agent: AgentProfileAgentId) -> rt::Result<()> {
        if from_agent == to_agent {
            return Err(profile_errors::invalid("Copy to a different agent: an item cannot be copied onto its own agent.").into());
        }
        assert_id_copyable(id)
    }

    /// `copy`'s `try` block: what it converts is added to `owned`, whose directories the caller removes.
    async fn import_converted(
        &self,
        portable: &PortableItem,
        from_agent: AgentProfileAgentId,
        to_agent: AgentProfileAgentId,
        on_conflict: ProfileConflictPolicy,
        owned: &mut Vec<PortableItem>,
    ) -> rt::Result<ProfileMutationResponse> {
        let conversion = (self.converter)(portable, from_agent, to_agent)?;
        owned.push(conversion.item.clone());
        assert_portable_receivable(to_agent, &conversion.item)?;
        let item = conversion.item;
        let response = self.mutate(to_agent, move |adapter| async move { adapter.import_item(item, on_conflict).await }).await?;
        Ok(ProfileMutationResponse { notes: [conversion.notes, response.notes].concat(), ..response })
    }

    /// `copy_preview`'s `try` block, over `head` (its item id and revision).
    async fn preview_portable(
        &self,
        portable: &PortableItem,
        from_agent: AgentProfileAgentId,
        to_agent: AgentProfileAgentId,
        on_conflict: ProfileConflictPolicy,
        taken: Option<&ProfileTakenNames>,
        head: ProfileCopyPreviewResponse,
        owned: &mut Vec<PortableItem>,
    ) -> rt::Result<ProfileCopyPreviewResponse> {
        let conversion = (self.converter)(portable, from_agent, to_agent)?;
        owned.push(conversion.item.clone());
        assert_portable_receivable(to_agent, &conversion.item)?;
        let converted = conversion.item;
        let kind = converted.kind();
        let name = if on_conflict == ProfileConflictPolicy::KeepBoth {
            self.keep_both_name(to_agent, kind, converted.name(), taken).await?
        } else {
            converted.name().to_owned()
        };
        let tree = match &converted {
            PortableItem::Mcp { .. } => None,
            PortableItem::Skill { dir, .. } => {
                let tree = read_preview_tree(dir).await?;
                Some(ProfilePreviewTree { files: rename_skill_file(tree.files, &name, to_agent)?, ..tree })
            }
            PortableItem::Command { frontmatter, body, .. } => {
                let text = serialize_markdown_document(frontmatter, body, yaml_options(to_agent))?;
                let file = ProfilePreviewFile { path: format!("{name}.md"), ..Default::default() };
                Some(ProfilePreviewTree { complete: true, files: vec![with_text(file, text)] })
            }
        };
        Ok(ProfileCopyPreviewResponse { kind, name, tree, notes: conversion.notes, ..head })
    }

    /// `create_from_import`'s `try` block.
    async fn import_items(&self, agent: AgentProfileAgentId, taken: &ProfileImportTake, on_conflict: ProfileConflictPolicy) -> rt::Result<ProfileMutationResponse> {
        if taken.items.is_empty() {
            return Err(profile_errors::import_failed("None of the picked items could be imported.").into());
        }
        // Refuse the whole import before anything is written if any item cannot land.
        for item in &taken.items {
            assert_portable_receivable(agent, item)?;
        }
        let (items, notes) = (taken.items.clone(), taken.notes.clone());
        self.mutate(agent, move |adapter| async move {
            let mut all = AdapterMutationResult { notes, ..Default::default() };
            for item in items {
                let result = adapter.import_item(item, on_conflict).await?;
                all.item_ids.extend(result.item_ids);
                all.notes.extend(result.notes);
            }
            Ok(all)
        })
        .await
    }

    async fn dispose_portable(&self, items: &[PortableItem]) {
        let mut dirs: IndexSet<&str> = IndexSet::new();
        for item in items {
            if let PortableItem::Skill { dir, .. } = item {
                dirs.insert(dir);
            }
        }
        for dir in dirs {
            if let Err(error) = rt::fs::rm(dir, RmOptions::RECURSIVE_FORCE).await {
                self.logger.warn(&format!("agent profile: removing the copy's temp dir {dir} failed: {}", error.message()));
            }
        }
    }

    // --- change detection ---

    fn can_watch(&self, agent: AgentProfileAgentId) -> bool {
        self.started.get() && !self.stopped.get() && self.adapters.contains_key(&agent) && (self.agent_info)(agent).installed
    }

    /// (Re-)opens the agent's watchers. `force` replaces live ones (the debounced check does, see the module doc); otherwise an armed agent is
    /// left alone. The new watchers are opened before the old are closed, so no event falls between them.
    fn arm(&self, agent: AgentProfileAgentId, force: bool) -> Promise<()> {
        if !self.can_watch(agent) {
            return Promise::resolved(());
        }
        let done = Deferred::new();
        {
            let mut watches = self.watches.borrow_mut();
            let state = watches.entry(agent).or_default();
            if let Some(arming) = &state.arming {
                return arming.clone();
            }
            if state.armed && !force {
                return Promise::resolved(());
            }
            state.arming = Some(done.promise());
        }
        let (me, armed) = (self.rc(), done.promise());
        rt::spawn(async move {
            match me.open_watchers(agent).await {
                Ok(handles) if !me.can_watch(agent) => close_all(&handles),
                Ok(handles) => {
                    let previous = me.with_watch_state(agent, |state| {
                        state.armed = true;
                        std::mem::replace(&mut state.handles, handles)
                    });
                    close_all(&previous);
                }
                Err(error) => {
                    me.logger.warn(&format!("agent profile: watching {}'s files failed: {}", label(agent), error.message()));
                    me.disarm(agent);
                }
            }
            me.with_watch_state(agent, |state| state.arming = None);
            done.resolve(());
        })
        .detach();
        armed
    }

    fn with_watch_state<T>(&self, agent: AgentProfileAgentId, change: impl FnOnce(&mut WatchState) -> T) -> T {
        change(self.watches.borrow_mut().entry(agent).or_default())
    }

    async fn open_watchers(&self, agent: AgentProfileAgentId) -> rt::Result<Vec<Rc<dyn ProfileWatchHandle>>> {
        let Some(adapter) = self.adapters.get(&agent) else { return Ok(Vec::new()) };
        let mut targets = IndexSet::new();
        for path in adapter.watch_paths() {
            targets.insert(self.watch_target(&path).await?);
        }
        let mut handles = Vec::new();
        for target in &targets {
            // Weak: the service owns the watch, not the other way round.
            let (changed, failed) = (self.me.clone(), self.me.clone());
            let on_change = move || {
                if let Some(me) = changed.upgrade() {
                    me.on_watch_event(agent);
                }
            };
            let on_error = move |error: &rt::Error| {
                if let Some(me) = failed.upgrade() {
                    me.on_watch_error(agent, error);
                }
            };
            match (self.watch)(target, Rc::new(on_change), Rc::new(on_error)) {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    close_all(&handles);
                    return Err(error);
                }
            }
        }
        Ok(handles)
    }

    /// The realpath of `path`, or of its nearest existing ancestor when it does not exist (yet).
    async fn watch_target(&self, path: &str) -> rt::Result<String> {
        let mut current = path::resolve(&[path]);
        loop {
            match (self.realpath)(current.clone()).await {
                Ok(real) => return Ok(real),
                Err(error) => {
                    let parent = path::dirname(&current);
                    if parent == current {
                        return Err(error);
                    }
                    current = parent.to_string();
                }
            }
        }
    }

    fn disarm(&self, agent: AgentProfileAgentId) {
        let handles = self.with_watch_state(agent, |state| {
            state.armed = false;
            std::mem::take(&mut state.handles)
        });
        close_all(&handles);
    }

    fn on_watch_event(&self, agent: AgentProfileAgentId) {
        if self.stopped.get() {
            return;
        }
        let me = self.rc();
        let timer = set_timeout(self.debounce_ms, move || {
            me.with_watch_state(agent, |state| state.timer = None);
            let checking = me.clone();
            rt::spawn(async move { checking.check(agent).await }).detach();
        })
        .unref();
        if let Some(previous) = self.with_watch_state(agent, |state| state.timer.replace(timer)) {
            previous.clear();
        }
    }

    fn on_watch_error(&self, agent: AgentProfileAgentId, error: &rt::Error) {
        if self.stopped.get() {
            return;
        }
        self.logger.warn(&format!(
            "agent profile: a watcher on {}'s files failed ({}); it is re-armed on the next read.",
            label(agent),
            error.message()
        ));
        self.disarm(agent);
    }

    /// The debounced check: re-arm, then recompute the revision (emitting `changed` when it moved).
    async fn check(&self, agent: AgentProfileAgentId) {
        if !self.can_watch(agent) {
            return;
        }
        self.arm(agent, true).await;
        if !self.can_watch(agent) {
            return;
        }
        if let Err(error) = self.read_snapshot(agent, RevisionCause::Watch).await {
            self.logger.warn(&format!("agent profile: re-reading {} after a change failed: {}", label(agent), error.message()));
        }
        self.lifecycle.files_changed.emit(&agent);
    }
}

#[async_trait(?Send)]
impl SessionProfileGlobalConfig for AgentProfileService {
    async fn snapshot(&self, agent: AgentProfileAgentId) -> rt::Result<AgentProfileSnapshot> {
        AgentProfileService::snapshot(self, agent).await
    }
    async fn read_item(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<ProfileItemDetail> {
        AgentProfileService::read_item(self, agent, id).await
    }
    async fn read_instructions(&self, agent: AgentProfileAgentId) -> rt::Result<ProfileInstructionsResponse> {
        AgentProfileService::read_instructions(self, agent).await
    }
    async fn export_item(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<PortableItem> {
        AgentProfileService::export_item(self, agent, id).await
    }
    async fn plugin_source(&self, agent: AgentProfileAgentId, marketplace: &str, plugin: &str) -> rt::Result<PluginSourceLocation> {
        AgentProfileService::plugin_source(self, agent, marketplace, plugin).await
    }
}

/// Every profile change → the `/events` bus on [`AGENT_PROFILE_CHANNEL`] as `agentProfile.changed {agent, revision}` (clients refetch when the
/// revision differs from theirs).
pub fn publish_agent_profile_events(service: &AgentProfileService, broadcaster: Rc<dyn EventPublisher>) {
    service.lifecycle.changed.on(move |payload| broadcaster.publish(AGENT_PROFILE_CHANNEL, "agentProfile.changed", rt::json::to_value(payload)));
}

fn label(agent: AgentProfileAgentId) -> &'static str {
    AGENT_PROFILE_AGENT_LABELS[agent]
}

/// The global instruction file each agent loads.
fn instructions_path_for(agent: AgentProfileAgentId, homes: &AgentHomes) -> String {
    match agent {
        AgentProfileAgentId::Claude => path::join(&[&homes.claude_dir, "CLAUDE.md"]),
        AgentProfileAgentId::Codex => path::join(&[&homes.codex_home, "AGENTS.md"]),
        AgentProfileAgentId::Grok => path::join(&[&homes.grok_home, "AGENTS.md"]),
        AgentProfileAgentId::Opencode => path::join(&[&homes.opencode_dir, "AGENTS.md"]),
    }
}

/// The snapshot's event-dedupe revision: a hash over everything the panel shows, independent of the order the adapter listed items and file
/// errors in and of object key order. `read_at` is excluded.
fn snapshot_revision(installed: bool, version: Option<&str>, raw: &AdapterSnapshot) -> String {
    let mut items: Vec<_> = raw.items.iter().collect();
    items.sort_by(|a, b| str16::compare(&a.id, &b.id));
    let mut file_errors: Vec<_> = raw.file_errors.iter().collect();
    file_errors.sort_by(|a, b| str16::compare(&a.path, &b.path).then_with(|| str16::compare(&a.message, &b.message)));
    content_hash(json!({
        "installed": installed,
        "version": version,
        "instructions": rt::json::to_value(&raw.instructions),
        "items": rt::json::to_value(&items),
        "fileErrors": rt::json::to_value(&file_errors),
    }))
}

fn has_marketplaces(agent: AgentProfileAgentId) -> bool {
    AGENT_PROFILE_KINDS[agent].contains(&ProfileItemKind::Marketplace)
}

fn no_marketplaces(agent: AgentProfileAgentId) -> rt::Error {
    profile_errors::kind_not_supported(label(agent), ProfileItemKind::Marketplace.as_str()).into()
}

/// The kind an id names (`<kind>:…`), when its prefix is one.
fn kind_of_id(id: &str) -> Option<ProfileItemKind> {
    parse_item_id(id).map(|parts| parts.kind)
}

fn assert_can_create(agent: AgentProfileAgentId, kind: ProfileItemKind) -> rt::Result<()> {
    if !AGENT_PROFILE_KINDS[agent].contains(&kind) {
        return Err(profile_errors::kind_not_supported(label(agent), kind.as_str()).into());
    }
    if !AGENT_PROFILE_CREATABLE_KINDS[agent].contains(&kind) {
        let message = format!("{} cannot create {} here.", label(agent), PROFILE_ITEM_KIND_LABELS[kind].many.to_lowercase());
        return Err(AgentProfileError::new(400, AgentProfileErrorCode::KindNotSupported, message).into());
    }
    Ok(())
}

fn assert_kind_copyable(kind: ProfileItemKind) -> rt::Result<()> {
    if !PROFILE_COPYABLE_KINDS.contains(&kind) {
        let message = format!("{} cannot be copied between agents.", PROFILE_ITEM_KIND_LABELS[kind].many);
        return Err(AgentProfileError::new(400, AgentProfileErrorCode::KindNotSupported, message).into());
    }
    Ok(())
}

/// An id that names no kind passes: the adapter answers for it.
fn assert_id_copyable(id: &str) -> rt::Result<()> {
    kind_of_id(id).map_or(Ok(()), assert_kind_copyable)
}

/// The shared per-kind name rules and the agent's MCP transports.
fn assert_draft_valid(agent: AgentProfileAgentId, draft: &ProfileItemDraft) -> rt::Result<()> {
    match draft {
        ProfileItemDraft::Mcp { mcp } => {
            assert_mcp_server_name(&mcp.name)?;
            assert_transport(agent, mcp.transport)
        }
        ProfileItemDraft::Skill { document } => assert_skill_name(&document.name),
        ProfileItemDraft::Command { document } => assert_command_name(&document.name),
        ProfileItemDraft::Hook { .. } | ProfileItemDraft::Plugin { .. } | ProfileItemDraft::Marketplace { .. } => Ok(()),
    }
}

/// A portable item (copied or imported) can land on `agent`: a creatable kind, a valid name.
fn assert_portable_receivable(agent: AgentProfileAgentId, item: &PortableItem) -> rt::Result<()> {
    assert_can_create(agent, item.kind().into())?;
    match item {
        PortableItem::Mcp { server } => {
            assert_mcp_server_name(&server.name)?;
            assert_transport(agent, server.transport)
        }
        PortableItem::Skill { name, .. } => assert_skill_name(name),
        PortableItem::Command { name, .. } => assert_command_name(name),
    }
}

fn assert_transport(agent: AgentProfileAgentId, transport: McpTransport) -> rt::Result<()> {
    if !MCP_TRANSPORTS[agent].contains(&transport) {
        return Err(profile_errors::invalid_item(format!("{} does not support {transport} MCP servers.", label(agent))).into());
    }
    Ok(())
}

fn close_all(handles: &[Rc<dyn ProfileWatchHandle>]) {
    for handle in handles {
        handle.close();
    }
}

/// How `agent` reads the frontmatter written for it.
fn yaml_options(agent: AgentProfileAgentId) -> FrontmatterYamlOptions {
    if agent == AgentProfileAgentId::Opencode { FrontmatterYamlOptions::V1_1 } else { FrontmatterYamlOptions::default() }
}

/// `file` holding `text`.
fn with_text(file: ProfilePreviewFile, text: String) -> ProfilePreviewFile {
    ProfilePreviewFile { size: text.len() as i64, sha256: rt::crypto::sha256_hex(&text), text: Some(text), ..file }
}

/// A skill's files with its `SKILL.md` frontmatter `name` set to `name`, as the adapters align a renamed import or copy (in place, or first).
/// A file that already carries it is left as it is.
fn rename_skill_file(files: Vec<ProfilePreviewFile>, name: &str, agent: AgentProfileAgentId) -> rt::Result<Vec<ProfilePreviewFile>> {
    let rename = |file: ProfilePreviewFile| {
        let Some(text) = file.text.as_deref().filter(|_| file.path == "SKILL.md") else { return Ok(file) };
        let Ok(mut document) = parse_markdown_document(text, FrontmatterYamlOptions::default()) else { return Ok(file) };
        if document.frontmatter.get("name").and_then(|value| value.as_str()) == Some(name) {
            return Ok(file);
        }
        let frontmatter = if document.frontmatter.contains_key("name") {
            document.frontmatter.insert("name".to_owned(), name.into());
            document.frontmatter
        } else {
            let mut named = Frontmatter::new();
            named.insert("name".to_owned(), name.into());
            named.extend(document.frontmatter);
            named
        };
        let text = serialize_markdown_document(&frontmatter, &document.body, yaml_options(agent))?;
        Ok(with_text(file, text))
    };
    files.into_iter().map(rename).collect()
}

/// Whether `path`'s realpath lies inside (or is) `root`'s realpath; false when either cannot be resolved.
async fn realpath_inside(root: &str, path: &str) -> bool {
    let (Ok(root), Ok(path)) = (rt::fs::realpath(root).await, rt::fs::realpath(path).await) else { return false };
    path == root || path.starts_with(&if root.ends_with('/') { root } else { format!("{root}/") })
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
#[cfg(test)]
#[path = "preview_reads_test.rs"]
mod preview_reads_test;
