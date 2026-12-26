//! Port of apps/daemon/src/agent-profile/service.ts
//!
//! The agent profile service (spec §4): the one door every route goes through to each agent's [`ProfileAdapter`]. Adapters own the formats;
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
//! - **Change detection is best-effort** (spec §4.7): `fs::watch` on the realpath of every `watch_paths()` entry (a missing path: its nearest
//!   existing ancestor), debounced per agent; every debounced check re-arms the watchers first (an atomic replace leaves a file watch on a
//!   dead inode, a missing path may exist now). A watcher error closes that agent's watchers; the next `snapshot()` re-arms them. Nothing runs
//!   after `stop()`.
//! - **Portable items carry real secret values** and are never logged; a skill directory a copy exports or converts is removed once the copy
//!   finishes.
//!
//! A mutation whose turn in the queue has come runs to its end even if its caller's future is dropped (the queue slot is an `rt::spawn`).
use super::daemon_mcp::McpCandidate;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_profile_1::agent_profile::convert::ProfileConverter;
use orq_agent_profile_1::agent_profile::import::ProfileImports;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{AgentHomes, KeepBothRequest, PluginSourceLocation, PortableItem, ProfileAdapter};
use orq_api_5::api_pkg::{
    AGENT_PROFILE_CHANNEL, AgentProfileAgentId, AgentProfileChangedPayload, AgentProfileOverviewResponse, AgentProfileSnapshot,
    MarketplacePluginEntry, ProfileConflictPolicy, ProfileCopyPreviewResponse, ProfileCopyableKind, ProfileImportDetailResponse,
    ProfileImportScanResponse, ProfileInstructionsResponse, ProfileItemDetail, ProfileItemDraft, ProfileItemFilesResponse, ProfileMutationResponse,
    ProfilePluginPreviewResponse, ProfileTakenNames,
};
use orq_root_3::broadcaster::EventPublisher;
use orq_session_profiles_2::session_profiles::imports::SessionProfileGlobalConfig;
use rt::console::Logger;
use rt::date::Date;
use rt::events::Emitter;
use rt::time::Timer;
use rt::{LocalBoxFuture, Promise};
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
    /// Called after every successful write to `agent`, fire-and-forget: its error is logged and swallowed. The OpenCode server recycling hook
    /// (spec §4.8).
    pub after_write: Option<Rc<dyn Fn(AgentProfileAgentId) -> LocalBoxFuture<'static, rt::Result<()>>>>,
    /// Default: `rt::console::console()`.
    pub logger: Option<Rc<dyn Logger>>,
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// Injected by tests; defaults to `fs::watch`.
    pub watch: Option<ProfileWatchFn>,
    /// Injected by tests; defaults to `fs::realpath`.
    pub realpath: Option<Rc<dyn Fn(String) -> LocalBoxFuture<'static, rt::Result<String>>>>,
    /// The change-detection debounce per agent (spec §4.7: 500 ms).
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
    /// snapshot; Agent Profiles re-prepare on it, spec §6.0).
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

const DEFAULT_DEBOUNCE_MS: i64 = 500;

/// The service. Its methods take `&self`; the clone of the `Rc` that queued work and watchers need comes from `me`.
pub struct AgentProfileService {
    me: Weak<AgentProfileService>,
    pub lifecycle: AgentProfileLifecycle,
    options: AgentProfileServiceOptions,
    /// Each agent's mutation chain tail; never fails.
    queues: RefCell<IndexMap<AgentProfileAgentId, Promise<()>>>,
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
            options,
            queues: RefCell::default(),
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
        todo!()
    }

    /// Closes every watcher and pending debounce timer, then every adapter's long-lived resources. In-flight mutations are not awaited (a CLI
    /// call may run to its own deadline; the daemon's stop backstop bounds shutdown). Idempotent; a failed close is logged.
    pub async fn stop(&self) {
        todo!()
    }

    // --- Reads (not queued) ---

    /// The agent's snapshot read from disk now. A not-installed agent (or one with no adapter) answers an empty snapshot with
    /// `installed: false` rather than failing, so the panel can say so.
    pub async fn snapshot(&self, agent: AgentProfileAgentId) -> rt::Result<AgentProfileSnapshot> {
        todo!()
    }

    /// Counts per kind per agent; one failing adapter reads as `counts: {}` (logged), never fails the whole.
    pub async fn overview(&self) -> AgentProfileOverviewResponse {
        todo!()
    }

    /// The editable detail of one item (secrets masked).
    pub async fn read_item(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<ProfileItemDetail> {
        todo!()
    }

    /// The agent's global instruction file.
    pub async fn read_instructions(&self, agent: AgentProfileAgentId) -> rt::Result<ProfileInstructionsResponse> {
        todo!()
    }

    /// The plugins a marketplace offers.
    pub async fn list_marketplace_plugins(&self, agent: AgentProfileAgentId, marketplace: &str) -> rt::Result<Vec<MarketplacePluginEntry>> {
        todo!()
    }

    // --- Approval-card reads (unified MCP design 2026-10-15 §7.1, §7.2) ---

    /// A skill's, command's or installed plugin's files in full, with hashes, and the item's revision now; a plugin's `provides` too.
    pub async fn item_files(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<ProfileItemFilesResponse> {
        todo!()
    }

    /// An open import scan in full (its source, commit and every candidate's files). TS defaults: `Fail`, an empty order.
    pub async fn import_detail(
        &self,
        agent: AgentProfileAgentId,
        import_id: &str,
        on_conflict: ProfileConflictPolicy,
        order: ImportDetailOrder,
    ) -> rt::Result<ProfileImportDetailResponse> {
        todo!()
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
        todo!()
    }

    /// Several keep-both names in order, each counting the ones before it as taken ([`ProfileAdapter::keep_both_names`]).
    pub async fn keep_both_names(
        &self,
        agent: AgentProfileAgentId,
        requests: &[KeepBothRequest],
        also_taken: Option<&ProfileTakenNames>,
    ) -> rt::Result<Vec<String>> {
        todo!()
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
        todo!()
    }

    /// A marketplace plugin before it is installed: its files, what it ships, the marketplace's commit.
    pub async fn plugin_preview(&self, agent: AgentProfileAgentId, marketplace: &str, plugin: &str) -> rt::Result<ProfilePluginPreviewResponse> {
        todo!()
    }

    /// A copyable item lifted out of `agent` WITH real secret values (Agent Profiles' Import from Global copies it into a profile; Global is
    /// not changed). Runs in the agent's queue like a copy's export. A skill's `dir` is a temp copy the CALLER removes. Never serialize it.
    pub async fn export_item(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<PortableItem> {
        todo!()
    }

    /// Where a marketplace plugin's files are before it is installed (read-only; [`ProfileAdapter::plugin_source`]).
    pub async fn plugin_source(&self, agent: AgentProfileAgentId, marketplace: &str, plugin: &str) -> rt::Result<PluginSourceLocation> {
        todo!()
    }

    /// An MCP item's current definition as a daemon-pointing candidate: REAL header/env values, for the daemon's own check only, never
    /// serialised or logged. `None` when `id` is not an MCP server's.
    pub async fn mcp_candidate(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<Option<McpCandidate>> {
        todo!()
    }

    // --- Mutations (queued per agent) ---

    /// Creates an item from a draft (the editor, a plugin or marketplace install). TS default: `Fail`.
    pub async fn create(
        &self,
        agent: AgentProfileAgentId,
        draft: ProfileItemDraft,
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse> {
        todo!()
    }

    /// Imports the picked candidates of a scan (spec §6). The import seam already produced items for this agent, so no conversion runs;
    /// `release()` is called whatever happens. TS default: `Fail`.
    pub async fn create_from_import(
        &self,
        agent: AgentProfileAgentId,
        import_id: &str,
        picks: &[String],
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse> {
        todo!()
    }

    /// Replaces an item's content; a plugin or a marketplace cannot be edited.
    pub async fn update(
        &self,
        agent: AgentProfileAgentId,
        id: &str,
        revision: &str,
        draft: ProfileItemDraft,
    ) -> rt::Result<ProfileMutationResponse> {
        todo!()
    }

    /// Turns an item on or off.
    pub async fn set_enabled(&self, agent: AgentProfileAgentId, id: &str, revision: &str, enabled: bool) -> rt::Result<ProfileMutationResponse> {
        todo!()
    }

    /// Deletes an item.
    pub async fn remove(&self, agent: AgentProfileAgentId, id: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        todo!()
    }

    /// Codex hooks only (spec §4.6).
    pub async fn trust(&self, agent: AgentProfileAgentId, id: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        todo!()
    }

    /// Writes the global instruction file; revision `""`: the file must not exist yet.
    pub async fn write_instructions(&self, agent: AgentProfileAgentId, text: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        todo!()
    }

    /// Grok only: fold the dead `GROK.md` into `AGENTS.md`.
    pub async fn migrate_legacy_instructions(&self, agent: AgentProfileAgentId, revision: &str) -> rt::Result<ProfileMutationResponse> {
        todo!()
    }

    /// Copies a copyable item from one agent to another (spec §6). The export runs in the SOURCE's queue and the import in the TARGET's, one
    /// after the other, never nested, so two opposite copies cannot deadlock. The response is the target's; converter notes come first. Any
    /// skill directory the export or the conversion produced is removed afterwards. TS default: `Fail`.
    pub async fn copy(
        &self,
        from_agent: AgentProfileAgentId,
        id: &str,
        to_agent: AgentProfileAgentId,
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse> {
        todo!()
    }

    // --- Imports ---

    /// Clones `url` and lists what it holds for `agent`.
    pub async fn scan_git(&self, agent: AgentProfileAgentId, url: &str) -> rt::Result<ProfileImportScanResponse> {
        todo!()
    }

    /// `file_path` stays the caller's: see [`ProfileImports::scan_upload`].
    pub async fn scan_upload(&self, agent: AgentProfileAgentId, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        todo!()
    }

    /// Every refusal `scan_upload` would answer before looking at the file (not installed, no import seam): the upload route calls it BEFORE
    /// reading the body, so a refused upload is never streamed to disk.
    pub fn assert_can_scan_upload(&self, agent: AgentProfileAgentId) -> rt::Result<()> {
        todo!()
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
