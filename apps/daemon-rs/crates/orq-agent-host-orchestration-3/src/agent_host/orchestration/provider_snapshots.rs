//! Port of apps/daemon/src/agent-host/orchestration/provider-snapshots.ts
//!
//! Agent host: the provider snapshot registry (spec §3.2, §4.1, §6.3, §4.6.4).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/makeManagedServerProvider.ts:64,129-152,174-179,207-283` (the interval loop, the one-permit
//! refresh semaphore, the identical-settings short circuit and the demand gate) and `apps/server/src/provider/providerStatusCache.ts:108-123` (the
//! on-disk cache, with identity carried *inside* the file because "the filename alone is not trusted as a routing key").
//!
//! Construction seeds pending snapshots; boot hydration replaces them with cache entries whose adapter, protocol and binary identities still match. Boot
//! probes only providers without a usable cache and never blocks readiness. Cached capabilities are replaced by the current adapter's capabilities.
//!
//! A five-minute refresh runs only while there are watchers. Reads also check the binary identity, at most once per provider every five seconds, and
//! queue a refresh if it changed. Every refresh shares one serial queue; reads serve the current snapshot while a refresh runs.
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_1::agent_host::services::{ProviderRefreshInput, ProviderSnapshotRegistry};
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::{Clock, SerialQueue};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AdapterCapabilities, AgentAdapterId, ProviderSnapshot, RuntimeEvent};
use rt::events::{Emitter, Subscription};
use rt::time::Timer;
use rt::{LocalBoxFuture, Promise, Result};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};

/// T3's default is five minutes and user-configurable; Orquester pins it.
const PROVIDER_SNAPSHOT_REFRESH_INTERVAL_MS: i64 = 5 * 60_000;

/// How often, at most, a READ may stat an adapter's bin to notice that the CLI moved under the host.
///
/// The check itself is one `realpath` + one `stat` of an already-resolved path, cheap enough to sit on `GET /providers`, which is what makes a moved
/// binary self-healing without a watcher, a timer or a client that knows to ask. It is still rate-limited per adapter: a client polling provider status
/// must not be able to turn every poll into filesystem traffic.
const PROVIDER_BIN_CHECK_INTERVAL_MS: i64 = 5_000;

/// At most this many per-cwd overlays are retained per provider (§4.6.4).
const MAX_WORKSPACE_SNAPSHOTS: usize = 16;

/// The current on-disk cache format. v1 carried no identity and is discarded.
const PROVIDER_SNAPSHOT_CACHE_VERSION: i64 = 2;

/// What a [`ProviderProbe::refresh`] is asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProbeInput {
    /// Refresh this directory's overlay.
    pub cwd: Option<String>,
    /// The snapshot held now, on automatic probes; `None` on one the user asked for.
    pub background: Option<Rc<ProviderSnapshot>>,
}

/// [`ProviderProbe::refresh`].
pub type ProbeRefresh = Rc<dyn Fn(ProbeInput) -> LocalBoxFuture<'static, Result<ProviderSnapshot>>>;

/// How the registry probes one adapter. [`ProviderProbe::new`] sets what every probe has.
#[derive(Clone)]
pub struct ProviderProbe {
    pub id: AgentAdapterId,
    pub refresh: ProbeRefresh,
    /// This probe's own ceiling, when `AGENT_HOST_DEADLINES.auth_probe_ms` is not enough (E9). A probe that has to **start a provider server** before it
    /// can read a catalogue needs a window covering the start as well as the read; every other probe keeps the tight auth window, so one slow provider
    /// never buys the rest a longer leash. `None`: `auth_probe_ms`.
    pub timeout_ms: Option<i64>,
    /// The §3.2 PENDING snapshot for this adapter, from its `checked_at`: what the registry seeds itself with at construction, before `load()` and before
    /// any probe. Synchronous by contract: it runs while the host is still wiring itself up.
    ///
    /// `None`: this provider simply has no row until its first probe. Every real adapter supplies one via `ADAPTER_PENDING_SNAPSHOTS`.
    pub pending: Option<Rc<dyn Fn(&str) -> ProviderSnapshot>>,
    /// What the cached snapshot on disk is CORRELATED against (layer two).
    ///
    /// The identity is written beside the snapshot and re-read at boot; an entry whose identity no longer matches is discarded rather than rendered, so a
    /// payload written by another host, another protocol version, or against a CLI that has since moved never reaches the client. Cheap and synchronous:
    /// at most a PATH resolution. A failure is logged and reads as unknown, never as a mismatch.
    ///
    /// *T3: `providerStatusCache.ts:115-160`: "Cache contents must still carry matching `instanceId` + `driver` identity before hydration. The filename
    /// alone is not trusted as a routing key."*
    pub identity: Option<Rc<dyn Fn() -> Result<ProviderCacheIdentity>>>,
}

impl ProviderProbe {
    /// A probe with only an id and a `refresh`.
    pub fn new<F>(id: AgentAdapterId, refresh: impl Fn(ProbeInput) -> F + 'static) -> Self
    where
        F: Future<Output = Result<ProviderSnapshot>> + 'static,
    {
        Self { id, refresh: Rc::new(move |input| Box::pin(refresh(input))), timeout_ms: None, pending: None, identity: None }
    }
}

/// The correlation stamp written next to each cached snapshot, and what a live read compares against too. For every field `None` is "unknown" (TS's
/// `undefined`), which never mismatches, and `Some(None)` is a known absence (`null`), which does.
///
/// `bin_path` is the CLI the snapshot describes: an `npm install -g` that moves the binary, or a launcher whose bin disappeared, invalidates the cache
/// the same boot rather than showing a version and a model list belonging to a binary that is no longer there. `version` is the CLI version the probe
/// read, kept for diagnosis and for the (rare) case where the path is stable across a reinstall.
///
/// **`bin_path` alone is not enough.** The native Claude installer resolves as a SYMLINK (`~/.local/bin/claude` →
/// `~/.local/share/claude/versions/<v>`), so an update moves the symlink's target and leaves the path the probe resolved exactly where it was. The stat
/// fields are what actually move: `bin_real_path` catches the native installer and every other "repoint the link" updater, `bin_mtime_ms` and
/// `bin_size_bytes` catch an updater that rewrites the file in place. All three come from one `realpath` + one `stat`, **never** from spawning the CLI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderCacheIdentity {
    /// The CLI this snapshot was probed against, absolute, or `Some(None)` for none.
    pub bin_path: Option<Option<String>>,
    /// The CLI version the probe read, when it read one.
    pub version: Option<Option<String>>,
    /// `realpath(bin_path)`: where the resolved bin actually pointed.
    pub bin_real_path: Option<Option<String>>,
    /// `mtimeMs` of the real file, truncated to whole milliseconds.
    pub bin_mtime_ms: Option<Option<i64>>,
    /// Size of the real file in bytes.
    pub bin_size_bytes: Option<Option<i64>>,
}

impl ProviderCacheIdentity {
    /// `{ binPath }`: what a probe's `identity` answers. The registry adds what the file itself says.
    pub fn of_bin(bin_path: Option<String>) -> Self {
        Self { bin_path: Some(bin_path), ..Self::default() }
    }
}

/// What [`create_provider_snapshot_registry`] runs on.
#[derive(Clone)]
pub struct ProviderSnapshotRegistryOptions {
    pub probes: Vec<ProviderProbe>,
    /// `<appdir>/daemon/agent`: the cache lands beside the thread store.
    pub state_dir: String,
    pub logger: Rc<dyn AdapterLogger>,
    /// `None`: the system clock.
    pub clock: Option<Rc<dyn Clock>>,
}

/// [`ManagedProviderSnapshotRegistry::refresh_detailed`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailedRefresh {
    pub snapshot: Rc<ProviderSnapshot>,
    pub changed: bool,
}

/// The registry [`create_provider_snapshot_registry`] makes: a [`ProviderSnapshotRegistry`] (its reads and refreshes are that trait's) with what the host
/// adds. Probes, listeners and the logger are called with no borrow of its state held, so they may read it back.
pub struct ManagedProviderSnapshotRegistry {
    /// Itself, for the work a call leaves running.
    this: Weak<Self>,
    clock: Rc<dyn Clock>,
    logger: Rc<dyn AdapterLogger>,
    /// `<state_dir>/provider-snapshots.json`.
    cache_path: String,
    probes: IndexMap<AgentAdapterId, ProviderProbe>,
    snapshots: RefCell<IndexMap<AgentAdapterId, Rc<ProviderSnapshot>>>,
    listeners: Emitter<AgentAdapterId>,
    /// The identity each stored snapshot was produced under (layer two).
    identities: RefCell<IndexMap<AgentAdapterId, ProviderCacheIdentity>>,
    /// goals §5.4: each adapter's CURRENT capabilities, the block every row is served with, whatever block it was cached with. Seeded from the pending seed,
    /// which is built from the same capability constant the adapter serves, and replaced by every live probe's own block, since a probe asks the running
    /// adapter itself. An adapter with neither yet has nothing to overlay.
    current_capabilities: RefCell<IndexMap<AgentAdapterId, AdapterCapabilities>>,
    /// One permit, so two clients opening Settings cannot run two probes.
    refresh_queue: SerialQueue,
    /// `<adapter>\0<cwd>` of the running `ensure_workspace_snapshot` calls: concurrent ones for one key collapse.
    in_flight_workspaces: RefCell<IndexSet<String>>,
    change_count: Cell<i64>,
    watchers: Cell<i64>,
    /// Adapters holding something better than a pending seed: a correlated cached snapshot or a live probe result. The watcher's priming is a no-op once
    /// every probe is in here.
    probed: RefCell<IndexSet<AgentAdapterId>>,
    primed: Cell<bool>,
    timer: RefCell<Option<Timer>>,
    stopped: Cell<bool>,
    persist_suspended: Cell<bool>,
    /// Settles when the last cache write queued has finished, whatever its outcome.
    persist_chain: RefCell<Promise<()>>,
    /// When each adapter's bin was last stat'ed (epoch ms), on the injected clock.
    last_bin_check_at: RefCell<IndexMap<AgentAdapterId, i64>>,
    /// Adapters with a bin-change refresh already in flight (idempotence).
    bin_refresh_queued: RefCell<IndexSet<AgentAdapterId>>,
}

/// A registry holding the probes' pending seeds. Nothing is read, probed or written before [`ManagedProviderSnapshotRegistry::load`],
/// [`ManagedProviderSnapshotRegistry::start_boot_refresh`] or a caller asks.
pub fn create_provider_snapshot_registry(options: ProviderSnapshotRegistryOptions) -> Rc<ManagedProviderSnapshotRegistry> {
    todo!()
}

impl ManagedProviderSnapshotRegistry {
    /// Fold an `auth.status` runtime event onto the cached snapshot (§7.7).
    ///
    /// A turn that hits an expired credential emits `auth.status {error}`, and that is the only fast signal there is: the periodic probe's
    /// `unauthenticated` verdict is minutes behind. Without this the event is dropped and the user sees only a failed turn with no explanation.
    pub fn apply_auth_status(&self, adapter_id: AgentAdapterId, event: &RuntimeEvent) {
        todo!()
    }

    /// Ref-counted demand: the background loop only runs while something watches. [`Subscription::off`] releases it, once; dropping it does not.
    pub fn add_watcher(&self) -> Subscription {
        todo!()
    }

    /// Layer two: load the persisted cache over the pending seed, keeping only entries whose identity still correlates with this host. Never fails and never
    /// persists: a bad, foreign or identity-less file is simply ignored.
    ///
    /// A cached entry is used **only when it correlates** with this host's current identity for that adapter; an uncorrelated one is dropped and the boot
    /// probe repopulates it. *T3: `Layers/ProviderRegistry.ts:292-352` and `:743-751`.*
    pub async fn load(&self) {
        todo!()
    }

    /// Layer three: kick one probe for every provider that did not hydrate a correlated cache entry, off the critical path. **Fire-and-forget**: it returns
    /// immediately, since a probe's deadline is seconds and readiness must not wait on it. Idempotent; a second call while the first pass runs does nothing.
    ///
    /// Re-probing a provider with a valid cache here made every deploy launch a heavyweight Claude SDK process that could block the event loop long enough
    /// for the supervisor to kill an otherwise-ready host. Manual and scheduled refreshes still probe providers with a usable cache.
    ///
    /// *T3: `makeManagedServerProvider.ts:280-284`.*
    pub fn start_boot_refresh(&self) {
        todo!()
    }

    /// Like [`ProviderSnapshotRegistry::refresh`], but also says whether anything actually changed: `agent.providers.changed` is gated on it (§6.3), and an
    /// identical configuration must not raise it.
    pub fn refresh_detailed(&self, adapter_id: AgentAdapterId, input: ProviderRefreshInput) -> Promise<Result<DetailedRefresh>> {
        todo!()
    }

    /// Await the in-flight cache write. The drain seam a test waits on (§9).
    pub async fn flush(&self) {
        todo!()
    }

    /// Bumped on every snapshot change, so a host-triggered one (a CLI upgraded under the host, a login going stale, an `auth.status` error) is visible to
    /// the daemon without it having to diff the whole snapshot list. `on_change` fires inside the host process only; this is what crosses the socket.
    pub fn change_count(&self) -> i64 {
        self.change_count.get()
    }

    /// Stop the background loop and every later write: a probe still in flight (the boot refresh, a per-cwd one) that finishes after this updates the
    /// in-memory snapshot and persists nothing: the host's appdir may be gone by then, and a write would `mkdir -p` it back. A write queued before still
    /// lands; [`Self::flush`] awaits it.
    pub fn stop(&self) {
        todo!()
    }

    /// Host updates (spec 2026-11-01 P2.3 R18, R21): a retiring host stops writing the shared cache file (the primary owns it) while it keeps probing and
    /// serving in memory; [`Self::resume_persistence`] (an unretire) writes what it holds now and every change after.
    pub fn suspend_persistence(&self) {
        self.persist_suspended.set(true);
    }

    /// Undoes [`Self::suspend_persistence`]; without one it does nothing.
    pub fn resume_persistence(&self) {
        todo!()
    }
}

impl ProviderSnapshotRegistry for ManagedProviderSnapshotRegistry {
    fn all(&self) -> Vec<Rc<ProviderSnapshot>> {
        todo!()
    }
    fn get(&self, adapter_id: AgentAdapterId) -> Option<Rc<ProviderSnapshot>> {
        todo!()
    }
    fn refresh(&self, adapter_id: AgentAdapterId, input: ProviderRefreshInput) -> Promise<Result<Rc<ProviderSnapshot>>> {
        todo!()
    }
    fn ensure_workspace_snapshot(&self, adapter_id: AgentAdapterId, cwd: &str) {
        todo!()
    }
    fn apply_usage_limits(&self, adapter_id: AgentAdapterId, event: &RuntimeEvent) {
        todo!()
    }
    fn on_change(&self, listener: Rc<dyn Fn(AgentAdapterId)>) -> Subscription {
        todo!()
    }
}
