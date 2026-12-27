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
use orq_adapters_1::agent_host::adapters::pending::is_pending_snapshot;
use orq_adapters_2::agent_host::adapters::ADAPTER_IDS;
use orq_agent_host_1::agent_host::services::{ProviderRefreshInput, ProviderSnapshotRegistry};
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::{Clock, SerialQueue, create_serial_queue, system_clock};
use orq_agent_host_support_1::agent_host::host_protocol::AGENT_HOST_PROTOCOL_VERSION;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, ProviderAuth, ProviderAuthStatus, ProviderSnapshot, ProviderSnapshotStatus, ProviderUsageLimits,
    ProviderUsageWindow, RuntimeEvent, WorkspaceSnapshot,
};
use rt::events::{Emitter, Subscription};
use rt::fs::{self, MkdirOptions, WriteFileOptions};
use rt::promise::after_microtasks;
use rt::time::{Timer, set_timeout};
use rt::{Error, LocalBoxFuture, Promise, Result, json, path};
use serde::Serialize;
use serde_json::{Value, json};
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

/// [`ProviderProbe::pending`].
pub type ProbePending = Rc<dyn Fn(&str) -> ProviderSnapshot>;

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
    pub pending: Option<ProbePending>,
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

/// Do two identities describe the SAME installed binary?
///
/// Only a field **both** sides actually know is compared: a value the current probe cannot name (no identity resolver, an unreadable path) is not evidence
/// of a mismatch and must never throw away a good cache or kick a probe. A known absence on both sides ("no such binary, then and now") correlates.
///
/// `version` is deliberately NOT compared: the cached row stamps the version the probe read, which the current side cannot know without spawning the CLI,
/// exactly what this check exists to avoid.
///
/// *T3: `Layers/ProviderRegistry.ts:330-346` (`isCachedProviderCorrelated`).*
fn same_bin_identity(left: &ProviderCacheIdentity, right: &ProviderCacheIdentity) -> bool {
    fn same<T: PartialEq>(left: &Option<T>, right: &Option<T>) -> bool {
        left.is_none() || right.is_none() || left == right
    }
    same(&left.bin_path, &right.bin_path)
        && same(&left.bin_real_path, &right.bin_real_path)
        && same(&left.bin_mtime_ms, &right.bin_mtime_ms)
        && same(&left.bin_size_bytes, &right.bin_size_bytes)
}

/// `identity` with what a `realpath` + `stat` of its resolved bin can say about it. Synchronous and deliberately tiny: it runs on the `GET /providers`
/// path.
///
/// Three answers, and the difference matters:
/// - an unknown `bin_path` (the probe has no identity resolver): nothing is known and nothing can mismatch.
/// - a known absence (the PATH walk found no binary): the stat fields are known absences too: "no binary" is a real, comparable fact.
/// - an unreadable path (a race with an installer mid-rename): nothing again. Unknown is never a mismatch; the next read looks again.
fn stat_bin_identity(identity: ProviderCacheIdentity) -> ProviderCacheIdentity {
    match &identity.bin_path {
        None => identity,
        Some(None) => ProviderCacheIdentity { bin_real_path: Some(None), bin_mtime_ms: Some(None), bin_size_bytes: Some(None), ..identity },
        Some(Some(bin_path)) => {
            let read = fs::sync::realpath(bin_path).and_then(|real| fs::sync::stat(&real).map(|stats| (real, stats)));
            let Ok((bin_real_path, stats)) = read else { return identity };
            ProviderCacheIdentity {
                bin_real_path: Some(Some(bin_real_path)),
                bin_mtime_ms: Some(Some(stats.mtime_ms().trunc() as i64)),
                bin_size_bytes: Some(Some(stats.size)),
                ..identity
            }
        }
    }
}

/// The identity as it is persisted: adapter + protocol + probe identity.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedIdentity {
    adapter_id: AgentAdapterId,
    host_protocol_version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    bin_path: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bin_real_path: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bin_mtime_ms: Option<Option<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bin_size_bytes: Option<Option<i64>>,
    version: Option<String>,
}

/// One row as it is persisted: identity first, snapshot second.
#[derive(Serialize)]
struct PersistedEntry {
    identity: PersistedIdentity,
    snapshot: Rc<ProviderSnapshot>,
}

#[derive(Serialize)]
struct PersistedSnapshots {
    version: i64,
    providers: IndexMap<AgentAdapterId, PersistedEntry>,
}

/// One cached row whose stamp is this host's: what it was probed against, and the snapshot.
struct CachedEntry {
    identity: ProviderCacheIdentity,
    snapshot: ProviderSnapshot,
}

fn normalise_identity_field(value: Option<&Value>) -> Option<Option<String>> {
    match value? {
        Value::Null => Some(None),
        value => value.as_str().map(|text| Some(text.to_owned())),
    }
}

fn normalise_identity_number(value: Option<&Value>) -> Option<Option<i64>> {
    match value? {
        Value::Null => Some(None),
        value => value.as_f64().map(|number| Some(number as i64)),
    }
}

/// The cache file is read back field-wise with a fallback, never trusted raw: an old bundle's payload outlives a deploy (AGENTS.md) and §8 makes the
/// host's own state outlive a rollback.
///
/// A row survives parsing only with an identity block, and only when the adapter id appears in **three** places that agree: the map key, the identity's own
/// `adapterId`, and the snapshot's `id`. Anything else (a v1 payload with no identity at all, a protocol version from another deploy, a hand-edited file) is
/// dropped here and the boot probe of layer three repopulates it.
///
/// `current` holds the capabilities each row is served with: a block another version wrote is never read, so it cannot cost its row.
///
/// *T3: `Layers/ProviderRegistry.ts:292-352`: "old identity-less payloads are discarded and the awaited refresh below repopulates the cache".*
fn parse_cached_snapshots(raw: &Value, current: &IndexMap<AgentAdapterId, AdapterCapabilities>) -> IndexMap<AgentAdapterId, CachedEntry> {
    let mut parsed = IndexMap::new();
    for (key, row) in json::get_object(raw, &["providers"]).into_iter().flatten() {
        let Some(id) = ADAPTER_IDS.iter().copied().find(|id| id.as_str() == key) else { continue };
        // v1 wrote the bare snapshot under the key and carried no identity.
        let (Some(identity), Some(snapshot)) = (json::get_object(row, &["identity"]), json::get_object(row, &["snapshot"])) else { continue };
        // Identity lives INSIDE the file: the key alone is not a routing key.
        let names_it = |value: Option<&Value>| value.and_then(Value::as_str) == Some(key);
        if !names_it(identity.get("adapterId")) || !names_it(snapshot.get("id")) {
            continue;
        }
        if identity.get("hostProtocolVersion").and_then(Value::as_f64) != Some(AGENT_HOST_PROTOCOL_VERSION as f64) {
            continue;
        }
        if !snapshot.get("installed").is_some_and(Value::is_boolean) || !snapshot.get("capabilities").is_some_and(Value::is_object) {
            continue;
        }
        let mut snapshot = snapshot.clone();
        if let Some(capabilities) = current.get(&id) {
            snapshot.insert("capabilities".to_owned(), json::to_value(capabilities));
        }
        // A row whose other fields this build cannot read is probed again, like the rest.
        let Ok(snapshot) = json::from_value(Value::Object(snapshot)) else { continue };
        let identity = ProviderCacheIdentity {
            bin_path: normalise_identity_field(identity.get("binPath")),
            version: normalise_identity_field(identity.get("version")),
            // A row written before the stat fields existed simply leaves them unknown, and therefore never a mismatch.
            bin_real_path: normalise_identity_field(identity.get("binRealPath")),
            bin_mtime_ms: normalise_identity_number(identity.get("binMtimeMs")),
            bin_size_bytes: normalise_identity_number(identity.get("binSizeBytes")),
        };
        parsed.insert(id, CachedEntry { identity, snapshot });
    }
    parsed
}

fn merge_usage_windows(current: &[ProviderUsageWindow], update: &[ProviderUsageWindow]) -> Vec<ProviderUsageWindow> {
    // `id` is stable per provider, so a sparse turn-driven update lands on the same row the probe produced (§4.1).
    let mut by_id: IndexMap<&str, ProviderUsageWindow> = current.iter().map(|window| (window.id.as_str(), window.clone())).collect();
    for window in update {
        let mut merged = window.clone();
        if let Some(held) = by_id.get(window.id.as_str()) {
            merged.resets_at = merged.resets_at.or_else(|| held.resets_at.clone());
            merged.window_duration_mins = merged.window_duration_mins.or(held.window_duration_mins);
            // `{ ...held, ...window }`: a key the held row lacks comes last.
            merged.origin = if held.resets_at.is_none() && merged.resets_at.is_some() { held.origin.then("resetsAt") } else { held.origin.clone() };
        }
        by_id.insert(&window.id, merged);
    }
    by_id.into_values().collect()
}

fn snapshots_equal(left: &ProviderSnapshot, right: &ProviderSnapshot) -> bool {
    // `checked_at` moves on every probe and is not a change the client cares about.
    let strip = |snapshot: &ProviderSnapshot| json::stringify(&ProviderSnapshot { checked_at: String::new(), ..snapshot.clone() });
    strip(left) == strip(right)
}

/// §4.6.4: "a probe that comes back empty never blanks a non-empty cached list". Per array and independently: a transient `EACCES` on a skills dir or a
/// `skills/list` timeout recovers to `[]` while the command list is still good, so a combined "both are empty" guard lets exactly that case through.
fn keep_non_empty<T: Clone>(next: Vec<T>, previous: Option<&Vec<T>>) -> Vec<T> {
    match previous {
        Some(previous) if next.is_empty() => previous.clone(),
        _ => next,
    }
}

/// A per-cwd probe refreshes just that overlay, never the machine catalog.
fn merge_workspace_overlay(previous: Option<&ProviderSnapshot>, fresh: ProviderSnapshot, cwd: Option<&str>) -> ProviderSnapshot {
    let Some(cwd) = cwd else {
        // A machine-level probe replaces the catalog, but an empty list in it must not blank a good cached one either. A full probe keeps whatever overlays
        // we already hold unless it brought its own.
        let kept = previous.filter(|_| fresh.workspace_snapshots.is_none()).and_then(|previous| previous.workspace_snapshots.clone());
        return ProviderSnapshot {
            slash_commands: keep_non_empty(fresh.slash_commands, previous.map(|previous| &previous.slash_commands)),
            skills: keep_non_empty(fresh.skills, previous.map(|previous| &previous.skills)),
            origin: if kept.is_some() { fresh.origin.then("workspaceSnapshots") } else { fresh.origin },
            workspace_snapshots: fresh.workspace_snapshots.or(kept),
            ..fresh
        };
    };
    // Machine-level fields always come from the freshest full probe we hold.
    let base = previous.unwrap_or(&fresh);
    let overlay = fresh.workspace_snapshots.iter().flatten().find(|entry| entry.cwd == cwd).cloned().unwrap_or_else(|| WorkspaceSnapshot {
        cwd: cwd.to_owned(),
        checked_at: fresh.checked_at.clone(),
        slash_commands: fresh.slash_commands.clone(),
        skills: fresh.skills.clone(),
        origin: rt::Origin::new(),
    });
    let kept = base.workspace_snapshots.iter().flatten().filter(|entry| entry.cwd != cwd).cloned();
    let previous_overlay = previous.and_then(|previous| previous.workspace_snapshots.iter().flatten().find(|entry| entry.cwd == cwd));
    let effective = WorkspaceSnapshot {
        slash_commands: keep_non_empty(overlay.slash_commands, previous_overlay.map(|entry| &entry.slash_commands)),
        skills: keep_non_empty(overlay.skills, previous_overlay.map(|entry| &entry.skills)),
        ..overlay
    };
    let origin = if base.workspace_snapshots.is_some() { base.origin.clone() } else { base.origin.then("workspaceSnapshots") };
    let workspace_snapshots = Some([effective].into_iter().chain(kept).take(MAX_WORKSPACE_SNAPSHOTS).collect());
    ProviderSnapshot { workspace_snapshots, origin, ..base.clone() }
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
    let clock = options.clock.unwrap_or_else(system_clock);
    // Layer 1: the pending seed, before `load()` and before any probe. *T3: `makeManagedServerProvider.ts:69-73`: `initialSnapshot(settings)` is resolved
    // at construction; the provider is never snapshot-less.*
    // Seeded WITHOUT notifying or persisting: nothing has changed, nobody has subscribed yet, and writing a pending row to disk would let it be hydrated as
    // if it were a probe result on the next boot.
    let mut snapshots = IndexMap::new();
    let mut current_capabilities = IndexMap::new();
    for probe in &options.probes {
        let Some(pending) = &probe.pending else { continue };
        let seed = pending(&clock.now_iso());
        current_capabilities.insert(probe.id, seed.capabilities.clone());
        snapshots.insert(probe.id, Rc::new(seed));
    }
    Rc::new_cyclic(|this| ManagedProviderSnapshotRegistry {
        this: this.clone(),
        clock,
        logger: options.logger,
        cache_path: path::join(&[&options.state_dir, "provider-snapshots.json"]),
        probes: options.probes.into_iter().map(|probe| (probe.id, probe)).collect(),
        snapshots: RefCell::new(snapshots),
        listeners: Emitter::new(),
        identities: RefCell::default(),
        current_capabilities: RefCell::new(current_capabilities),
        refresh_queue: create_serial_queue(),
        in_flight_workspaces: RefCell::default(),
        change_count: Cell::new(0),
        watchers: Cell::new(0),
        probed: RefCell::default(),
        primed: Cell::new(false),
        timer: RefCell::default(),
        stopped: Cell::new(false),
        persist_suspended: Cell::new(false),
        persist_chain: RefCell::new(Promise::resolved(())),
        last_bin_check_at: RefCell::default(),
        bin_refresh_queued: RefCell::default(),
    })
}

impl ManagedProviderSnapshotRegistry {
    /// Itself, for a closure that outlives the call. It only exists inside the `Rc` its constructor made.
    fn shared(&self) -> Rc<Self> {
        self.this.upgrade().expect("a registry lives in the Rc that made it")
    }

    /// The snapshot held for an adapter, without a look at its binary.
    fn held(&self, adapter_id: AgentAdapterId) -> Option<Rc<ProviderSnapshot>> {
        self.snapshots.borrow().get(&adapter_id).cloned()
    }

    fn identity_of(&self, adapter_id: AgentAdapterId) -> Option<ProviderCacheIdentity> {
        let identity = self.probes.get(&adapter_id)?.identity.as_ref()?;
        // The probe names the resolved path (a PATH walk); the stat says which binary that path is pointing at right now. Neither spawns anything.
        match identity() {
            Ok(identity) => Some(stat_bin_identity(identity)),
            Err(error) => {
                // An identity that cannot be read is "unknown", never a mismatch: it must not be able to throw away a good cache or fail a refresh.
                self.logger.warn(&format!("provider identity failed for {}", adapter_id.as_str()), Some((&error).into()));
                None
            }
        }
    }

    fn with_current_capabilities(&self, snapshot: ProviderSnapshot) -> ProviderSnapshot {
        match self.current_capabilities.borrow().get(&snapshot.id) {
            Some(capabilities) => ProviderSnapshot { capabilities: capabilities.clone(), ..snapshot },
            None => snapshot,
        }
    }

    fn persist(&self) {
        // A stopped registry writes nothing (see `stop`): a late probe's write would make a deleted appdir again.
        if self.stopped.get() || self.persist_suspended.get() {
            return;
        }
        let (this, previous) = (self.shared(), self.persist_chain.borrow().clone());
        *self.persist_chain.borrow_mut() = rt::spawn(async move {
            // What is written is what is held once the write before this one is done, never on the caller's stack.
            after_microtasks(1).await;
            previous.await;
            if let Err(error) = this.write_cache().await {
                // Diagnostics never block the host.
                this.logger.warn("failed to persist provider snapshots", Some((&error).into()));
            }
        });
    }

    async fn write_cache(&self) -> Result<()> {
        let body = json::stringify_pretty(&PersistedSnapshots { version: PROVIDER_SNAPSHOT_CACHE_VERSION, providers: self.persisted_entries() }, 2);
        fs::mkdir(&path::dirname(&self.cache_path), MkdirOptions::RECURSIVE).await?;
        let tmp = format!("{}.tmp", self.cache_path);
        fs::write_file_with(&tmp, body, WriteFileOptions::default().mode(0o600)).await?;
        fs::rename(&tmp, &self.cache_path).await
    }

    fn persisted_entries(&self) -> IndexMap<AgentAdapterId, PersistedEntry> {
        let identities = self.identities.borrow();
        self.snapshots
            .borrow()
            .iter()
            // A pending seed is NOT cacheable: it is the absence of a probe, and hydrating it next boot would masquerade as one.
            .filter(|(_, snapshot)| !is_pending_snapshot(snapshot))
            .map(|(id, snapshot)| {
                let ProviderCacheIdentity { bin_path, version: _, bin_real_path, bin_mtime_ms, bin_size_bytes } =
                    identities.get(id).cloned().unwrap_or_default();
                let identity = PersistedIdentity {
                    adapter_id: *id,
                    host_protocol_version: AGENT_HOST_PROTOCOL_VERSION,
                    bin_path,
                    bin_real_path,
                    bin_mtime_ms,
                    bin_size_bytes,
                    version: snapshot.version.clone(),
                };
                (*id, PersistedEntry { identity, snapshot: snapshot.clone() })
            })
            .collect()
    }

    /// Takes a snapshot in; whether it changed anything.
    ///
    /// The cache identity is NOT resolved here: `apply_usage_limits` and `apply_auth_status` come this way on every turn, and resolving a binary against
    /// PATH on each would put a handful of stats on a hot path for a value that only a probe can change. `refresh_one` stamps it instead.
    fn store(&self, snapshot: impl Into<Rc<ProviderSnapshot>>) -> bool {
        let snapshot = snapshot.into();
        let id = snapshot.id;
        let previous = self.held(id);
        // An identical configuration short-circuits: no change event, no rewrite. The pending guard is explicit so a probe that somehow answers the
        // pending shape still counts as the first real result rather than being swallowed.
        let unchanged = previous.is_some_and(|previous| !is_pending_snapshot(&previous) && snapshots_equal(&previous, &snapshot));
        self.snapshots.borrow_mut().insert(id, snapshot);
        if unchanged {
            return false;
        }
        self.probed.borrow_mut().insert(id);
        self.change_count.set(self.change_count.get() + 1);
        self.persist();
        self.listeners.emit(&id);
        true
    }

    /// One probe, from its call to the snapshot it leaves. `explicit`: the user asked for it.
    async fn refresh_one(self: Rc<Self>, adapter_id: AgentAdapterId, cwd: Option<String>, explicit: bool) -> Result<DetailedRefresh> {
        let Some(probe) = self.probes.get(&adapter_id) else {
            return Err(Error::new(format!("No adapter registered for '{}'.", adapter_id.as_str())));
        };
        let background = if explicit { None } else { self.held(adapter_id) };
        let deadline = DeadlineOptions::new(
            format!("provider-snapshot:{}", probe.id.as_str()),
            probe.timeout_ms.unwrap_or(AGENT_HOST_DEADLINES.auth_probe_ms),
        );
        let fresh = with_deadline((probe.refresh)(ProbeInput { cwd: cwd.clone(), background }), deadline).await?;
        // The identity this probe ran under, recorded before the store so the cache it writes can be correlated on the next boot (layer two).
        match self.identity_of(adapter_id) {
            Some(identity) => {
                self.identities.borrow_mut().insert(adapter_id, identity);
            }
            None => {
                self.identities.borrow_mut().shift_remove(&adapter_id);
            }
        }
        // The running adapter's own word on what it can do (goals §5.4). A cwd probe merges onto the stored row, so the block is re-stamped either way.
        self.current_capabilities.borrow_mut().insert(adapter_id, fresh.capabilities.clone());
        let merged = merge_workspace_overlay(self.held(adapter_id).as_deref(), fresh, cwd.as_deref());
        let snapshot = Rc::new(self.with_current_capabilities(merged));
        let changed = self.store(snapshot.clone());
        Ok(DetailedRefresh { snapshot, changed })
    }

    fn schedule_next(&self) {
        if self.stopped.get() || self.watchers.get() == 0 || self.timer.borrow().is_some() {
            return;
        }
        let this = self.shared();
        let timer = set_timeout(PROVIDER_SNAPSHOT_REFRESH_INTERVAL_MS, move || {
            this.timer.take();
            rt::spawn(async move {
                this.clone().refresh_all_now(false).await;
                this.schedule_next();
            })
            .detach();
        });
        self.timer.replace(Some(timer.unref()));
    }

    fn clear_timer(&self) {
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
    }

    async fn refresh_all_now(self: Rc<Self>, only_unprobed: bool) {
        for &adapter_id in ADAPTER_IDS {
            if !self.probes.contains_key(&adapter_id) || (only_unprobed && self.probed.borrow().contains(&adapter_id)) {
                continue;
            }
            if let Err(error) = self.queue_background_refresh(adapter_id).await {
                // A probe failure keeps the last good snapshot; it never fails the loop.
                self.warn_refresh_failed(adapter_id, &error);
            }
        }
    }

    fn queue_background_refresh(&self, adapter_id: AgentAdapterId) -> Promise<Result<DetailedRefresh>> {
        let this = self.shared();
        self.refresh_queue.run(move || this.refresh_one(adapter_id, None, false))
    }

    fn warn_refresh_failed(&self, adapter_id: AgentAdapterId, error: &Error) {
        self.logger.warn(&format!("provider snapshot refresh failed for {}", adapter_id.as_str()), Some(error.into()));
    }

    /// Has this adapter's CLI moved since the snapshot we are about to serve was probed? If so, kick **one** background refresh and serve the current
    /// snapshot anyway.
    ///
    /// The incident this closes: an update from Settings → Agents repointed `~/.local/bin/claude` at a new version and the host kept serving the catalogue it
    /// probed two hours earlier. Nothing told the host the binary had changed; now the read itself does.
    ///
    /// Four rules hold it in place:
    /// - **Never awaited.** A read returns what it holds; the refresh lands later and reaches the client through the change listener.
    /// - **One at a time**, through the same one-permit chain the interval uses, so it can never race a client's `POST …/refresh`.
    /// - **Rate-limited per adapter** ([`PROVIDER_BIN_CHECK_INTERVAL_MS`]), so a client polling `/providers` cannot turn reads into filesystem traffic.
    /// - **Unknown is never a mismatch**, see [`same_bin_identity`].
    ///
    /// The interval tick needs no separate check: it re-probes every adapter and re-stamps the identity as it goes.
    fn check_bin_identity(&self, adapter_id: AgentAdapterId) {
        if self.stopped.get() || self.bin_refresh_queued.borrow().contains(&adapter_id) {
            return;
        }
        // Nothing probed yet: there is no identity to compare against, and layer three's boot probe is already on its way.
        let Some(stored) = self.identities.borrow().get(&adapter_id).cloned() else { return };
        let now = self.clock.now().get_time() as i64;
        let last = self.last_bin_check_at.borrow().get(&adapter_id).copied();
        if last.is_some_and(|last| now - last < PROVIDER_BIN_CHECK_INTERVAL_MS) {
            return;
        }
        self.last_bin_check_at.borrow_mut().insert(adapter_id, now);
        let Some(current) = self.identity_of(adapter_id).filter(|current| !same_bin_identity(&stored, current)) else { return };
        let names = |identity: &ProviderCacheIdentity| identity.bin_real_path.clone().flatten().or_else(|| identity.bin_path.clone().flatten());
        let detail = json!({ "adapterId": adapter_id, "binPath": current.bin_path.clone().flatten(), "was": names(&stored), "now": names(&current) });
        self.logger.info(&format!("provider CLI changed under the host, re-probing {}", adapter_id.as_str()), Some(detail.into()));
        self.bin_refresh_queued.borrow_mut().insert(adapter_id);
        let (this, refreshed) = (self.shared(), self.queue_background_refresh(adapter_id));
        rt::spawn(async move {
            if let Err(error) = refreshed.await {
                this.warn_refresh_failed(adapter_id, &error);
            }
            this.bin_refresh_queued.borrow_mut().shift_remove(&adapter_id);
        })
        .detach();
    }

    /// Fold an `auth.status` runtime event onto the cached snapshot (§7.7).
    ///
    /// A turn that hits an expired credential emits `auth.status {error}`, and that is the only fast signal there is: the periodic probe's
    /// `unauthenticated` verdict is minutes behind. Without this the event is dropped and the user sees only a failed turn with no explanation.
    pub fn apply_auth_status(&self, adapter_id: AgentAdapterId, event: &RuntimeEvent) {
        let Some(event) = event.as_auth_status() else { return };
        let Some(snapshot) = self.held(adapter_id) else { return };
        if let Some(error) = event.payload.error.as_deref().filter(|error| !error.is_empty()) {
            self.store(ProviderSnapshot {
                // R8-M4: `error`, not `degraded`. The client's `authErrorMessage` (§7.7's toast) fires for `auth.status === "unauthenticated"` or
                // `status === "error"`, and deliberately not for `degraded`, which `codex/probe.ts` and `opencode/index.ts` set for reasons that have nothing
                // to do with auth.
                status: ProviderSnapshotStatus::Error,
                message: Some(error.to_owned()),
                // The probe decides `authenticated` vs `unauthenticated`; a turn-time failure only says the credential did not work just now, so the enum moves
                // to `unknown` rather than claiming a verdict the probe has not reached. The toast's second arm asks only for "not authenticated", so `unknown`
                // still reaches it.
                auth: ProviderAuth { status: ProviderAuthStatus::Unknown, ..snapshot.auth.clone() },
                checked_at: self.clock.now_iso(),
                origin: if snapshot.message.is_some() { snapshot.origin.clone() } else { snapshot.origin.then("message") },
                ..(*snapshot).clone()
            });
            return;
        }
        // A clean `auth.status` clears a previously reported error. Both spellings are accepted so a snapshot stored by a pre-R8-M4 host still clears.
        if matches!(snapshot.status, ProviderSnapshotStatus::Error | ProviderSnapshotStatus::Degraded) && snapshot.message.is_some() {
            self.store(ProviderSnapshot {
                status: ProviderSnapshotStatus::Ready,
                message: None,
                checked_at: self.clock.now_iso(),
                ..(*snapshot).clone()
            });
        }
    }

    /// Ref-counted demand: the background loop only runs while something watches. [`Subscription::off`] releases it, once; dropping it does not.
    pub fn add_watcher(&self) -> Subscription {
        self.watchers.set(self.watchers.get() + 1);
        // A watcher can prime a registry whose boot refresh has not started.
        if !self.primed.get() && ADAPTER_IDS.iter().any(|id| self.probes.contains_key(id) && !self.probed.borrow().contains(id)) {
            self.primed.set(true);
            rt::spawn(self.shared().refresh_all_now(true)).detach();
        }
        self.schedule_next();
        let (this, released) = (self.shared(), Cell::new(false));
        Subscription::new(move || {
            if released.replace(true) {
                return;
            }
            this.watchers.set((this.watchers.get() - 1).max(0));
            if this.watchers.get() == 0 {
                this.clear_timer();
            }
        })
    }

    /// Layer two: load the persisted cache over the pending seed, keeping only entries whose identity still correlates with this host. Never fails and never
    /// persists: a bad, foreign or identity-less file is simply ignored.
    ///
    /// A cached entry is used **only when it correlates** with this host's current identity for that adapter; an uncorrelated one is dropped and the boot
    /// probe repopulates it. *T3: `Layers/ProviderRegistry.ts:292-352` and `:743-751`.*
    pub async fn load(&self) {
        let entries = match fs::read_file_to_string(&self.cache_path).await.and_then(|raw| json::parse(&raw)) {
            Ok(raw) => parse_cached_snapshots(&raw, &self.current_capabilities.borrow()),
            // No cache, or an unreadable one: the first live probe fills it.
            Err(_) => return,
        };
        for (id, CachedEntry { identity, snapshot }) in entries {
            if !self.probes.contains_key(&id) {
                // A snapshot for an adapter this host does not serve.
                continue;
            }
            if let Some(current) = self.identity_of(id)
                && !same_bin_identity(&identity, &current)
            {
                let detail = json!({ "adapterId": id, "cachedBinPath": identity.bin_path.flatten(), "binPath": current.bin_path.flatten() });
                self.logger.warn("provider status cache identity mismatch, ignoring", Some(detail.into()));
                continue;
            }
            if is_pending_snapshot(&snapshot) {
                // Defensive: a pending row is never written, and hydrating one would claim a probe that never happened.
                continue;
            }
            if !snapshot.installed && matches!(identity.bin_path, Some(Some(_))) {
                // "Not installed" stamped with a binary the PATH walk found contradicts itself: an adapter probed with a stale bin. Probe again at boot rather
                // than serve a missing CLI until the next refresh.
                continue;
            }
            // Everything the probe learned, with what the adapter can do TODAY (goals §5.4): the cached block is the probing host's.
            let snapshot = self.with_current_capabilities(snapshot);
            self.snapshots.borrow_mut().insert(id, Rc::new(snapshot));
            // The identity the CACHED snapshot was produced under, not the one just read: `identities` means "what this snapshot describes", and the correlation
            // above already proved the two agree on everything both sides know.
            self.identities.borrow_mut().insert(id, identity);
            self.probed.borrow_mut().insert(id);
        }
    }

    /// Layer three: kick one probe for every provider that did not hydrate a correlated cache entry, off the critical path. **Fire-and-forget**: it returns
    /// immediately, since a probe's deadline is seconds and readiness must not wait on it. Idempotent; a second call while the first pass runs does nothing.
    ///
    /// Re-probing a provider with a valid cache here made every deploy launch a heavyweight Claude SDK process that could block the event loop long enough
    /// for the supervisor to kill an otherwise-ready host. Manual and scheduled refreshes still probe providers with a usable cache.
    ///
    /// *T3: `makeManagedServerProvider.ts:280-284`.*
    pub fn start_boot_refresh(&self) {
        if self.stopped.get() || self.primed.replace(true) {
            return;
        }
        rt::spawn(self.shared().refresh_all_now(true)).detach();
    }

    /// Like [`ProviderSnapshotRegistry::refresh`], but also says whether anything actually changed: `agent.providers.changed` is gated on it (§6.3), and an
    /// identical configuration must not raise it.
    pub fn refresh_detailed(&self, adapter_id: AgentAdapterId, input: ProviderRefreshInput) -> Promise<Result<DetailedRefresh>> {
        let this = self.shared();
        self.refresh_queue.run(move || async move { this.refresh_one(adapter_id, input.cwd, true).await })
    }

    /// Await the in-flight cache write. The drain seam a test waits on (§9).
    pub async fn flush(&self) {
        let writing = self.persist_chain.borrow().clone();
        writing.await;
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
        self.stopped.set(true);
        self.clear_timer();
        self.listeners.remove_all();
    }

    /// Host updates (spec 2026-11-01 P2.3 R18, R21): a retiring host stops writing the shared cache file (the primary owns it) while it keeps probing and
    /// serving in memory; [`Self::resume_persistence`] (an unretire) writes what it holds now and every change after.
    pub fn suspend_persistence(&self) {
        self.persist_suspended.set(true);
    }

    /// Undoes [`Self::suspend_persistence`]; without one it does nothing.
    pub fn resume_persistence(&self) {
        if self.persist_suspended.replace(false) {
            self.persist();
        }
    }
}

impl ProviderSnapshotRegistry for ManagedProviderSnapshotRegistry {
    fn all(&self) -> Vec<Rc<ProviderSnapshot>> {
        for adapter_id in self.probes.keys() {
            self.check_bin_identity(*adapter_id);
        }
        let snapshots = self.snapshots.borrow();
        ADAPTER_IDS.iter().filter_map(|id| snapshots.get(id).cloned()).collect()
    }
    fn get(&self, adapter_id: AgentAdapterId) -> Option<Rc<ProviderSnapshot>> {
        self.check_bin_identity(adapter_id);
        self.held(adapter_id)
    }
    fn refresh(&self, adapter_id: AgentAdapterId, input: ProviderRefreshInput) -> Promise<Result<Rc<ProviderSnapshot>>> {
        let refreshed = self.refresh_detailed(adapter_id, input);
        rt::spawn(async move { Ok(refreshed.await?.snapshot) })
    }
    fn ensure_workspace_snapshot(&self, adapter_id: AgentAdapterId, cwd: &str) {
        let key = format!("{}\0{cwd}", adapter_id.as_str());
        if self.in_flight_workspaces.borrow().contains(&key) {
            return;
        }
        if self.held(adapter_id).is_some_and(|held| held.workspace_snapshots.iter().flatten().any(|entry| entry.cwd == cwd)) {
            // Never re-probe a cwd we already hold.
            return;
        }
        self.in_flight_workspaces.borrow_mut().insert(key.clone());
        let (this, probing, cwd) = (self.shared(), self.shared(), cwd.to_owned());
        let refreshed = self.refresh_queue.run(move || async move { probing.refresh_one(adapter_id, Some(cwd), false).await });
        rt::spawn(async move {
            if let Err(error) = refreshed.await {
                this.logger.warn(&format!("workspace snapshot refresh failed for {}", adapter_id.as_str()), Some((&error).into()));
            }
            this.in_flight_workspaces.borrow_mut().shift_remove(&key);
        })
        .detach();
    }
    fn apply_usage_limits(&self, adapter_id: AgentAdapterId, event: &RuntimeEvent) {
        let Some(event) = event.as_account_rate_limits_updated() else { return };
        let Some(snapshot) = self.held(adapter_id) else { return };
        let held = snapshot.usage_limits.as_ref();
        self.store(ProviderSnapshot {
            usage_limits: Some(ProviderUsageLimits {
                checked_at: self.clock.now_iso(),
                windows: merge_usage_windows(held.map_or(&[], |limits| &limits.windows), &event.payload.limits.windows),
                unavailable: held.and_then(|limits| limits.unavailable.clone()),
                origin: rt::Origin::new(),
            }),
            origin: if held.is_some() { snapshot.origin.clone() } else { snapshot.origin.then("usageLimits") },
            ..(*snapshot).clone()
        });
    }
    fn on_change(&self, listener: Rc<dyn Fn(AgentAdapterId)>) -> Subscription {
        self.listeners.on(move |adapter_id| listener(*adapter_id))
    }
}
