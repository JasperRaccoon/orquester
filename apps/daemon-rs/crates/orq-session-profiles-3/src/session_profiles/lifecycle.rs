//! Port of apps/daemon/src/session-profiles/lifecycle.ts
//!
//! Agent Profiles, the preparation lifecycle (spec §6.5): turns a profile into ready-to-launch prepared directories, one per KEY
//! `(profile_id, agent, account_key)`, tracks their readiness and keeps them fresh. The per-agent preparers (`preparer.rs`) do the
//! agent-specific work; this owns everything around them.
//!
//! Keys. `account_key` is `session_profile_account_key(account_id)` for a `per_account` preparer (Codex; the System account is
//! `SESSION_PROFILE_SYSTEM_ACCOUNT_KEY` and its "account home" is the agent's system home) and `SESSION_PROFILE_SHARED_ACCOUNT_KEY` otherwise
//! (the account id is then ignored and `ctx.account_home` is `None`).
//!
//! Layout: a key's dir `session_profile_prepared_key_dir(…)` holds immutable VERSION dirs `session_profile_prepared_dir(…, version)` and the
//! pointer `current.json` (`{"schema": 1, "version"}`) naming the current one. A version name (`v-<fingerprint>-<time>-<random>`) is never
//! reused, and nothing modifies a version dir once it is published: for Codex and Grok it IS a running chat's config home, and OpenCode servers
//! read it. Running chats keep the version they launched with; new launches get the current one (spec §5.6).
//!
//! Invariants:
//! - **Atomic publish.** read_source, `resolve_for_agent`, a fresh 0700 dir under `session_profile_staging_dir`, `prepare`, `validate`,
//!   `write_prepared_manifest` LAST, the staging dir renamed to a NEW version dir, `current.json` replaced (temp + rename). The pointer always
//!   names a complete dir; a reader sees the old or the new version, never none. A failure anywhere removes the staging dir (and an unpointed
//!   new version) and leaves the current version untouched.
//! - **Leased GC.** A non-current version (or a legacy unversioned key dir) is removed only when [`PreparedDirLeases::in_use`] does not list it
//!   and it was not handed out by `ensure_ready` within [`SESSION_PROFILE_HANDOUT_GRACE_MS`] (a launch between `ensure_ready` and the host
//!   registering its session). Without a leases source, while it is not `available()` (quietly: the daemon's boot, before the host is adopted) or
//!   when `in_use()` fails, nothing non-current is removed. GC runs after each publish, on profile delete, after `start()`, when the leases
//!   become available again ([`PreparedDirLeases::on_available`]), every [`SESSION_PROFILE_GC_INTERVAL_MS`] after `start()` and on `gc()`; per
//!   key it runs in the key's job chain (never during that key's preparation).
//! - **Per-key serialization, global cap.** Jobs of one key run one at a time (a promise chain); at most one more waits behind the running one
//!   and every request in the meantime joins it. Different keys run concurrently, at most `concurrency` (default 2) preparations at once.
//! - **Staleness** is a fingerprint stored in the manifest: profile revision + preparer `version` + agent CLI version + the content hash of every
//!   file the preparer's `inputs()` names. Every job recomputes it first; a match with the dir on disk is a no-op (`mark_stale` forces one).
//! - **Failures stick per fingerprint.** A background job does not retry a failure for the same fingerprint. A launch (`ensure_ready`) waits for
//!   the key's jobs in flight; when one of them ran a preparation, that outcome is the launch's answer, otherwise the launch retries once.
//! - **No secrets out.** A failure reason has every MCP env/header value of the resolved profile redacted before it reaches status, events,
//!   errors or logs. The fingerprint is a hash.
//!
//! Triggers: `attach(service.events)`: `changed` re-prepares every known key of the profile and seeds its default keys (the shared key, or the
//! family's default account for a `per_account` preparer); `deleted` waits for the profile's jobs to settle, removes every key's pointer and
//! collects the profile's versions (leased ones stay until a later GC finds them unleased). `start()` (daemon boot) empties the staging root,
//! drops the pointers of deleted profiles, checks every profile's keys in the background and then collects garbage.
//! `global_config_changed(agent)` (the agent-profile service's file watcher) re-checks that agent's keys; only those whose inputs changed
//! re-prepare.
//!
//! Status per agent (`status`, `prepare_status_source`, the `prepare_status` event): no preparer: `not-prepared` with a "not supported yet"
//! reason; otherwise across the agent's keys of the profile: any `failed`: `failed` (its reason); else any `preparing`: `preparing`; else any key
//! ready for the profile's current revision: `ready`; else `not-prepared` (nothing built, or only for an older revision). `updated_at` is the
//! latest change among the keys.
use super::launch::ProfileLaunchLifecycle;
use super::manifest::{PREPARED_MANIFEST_FILE, PreparedManifest, parse_prepared_manifest, write_new_synced, write_prepared_manifest};
use super::preparer::{
    SessionProfilePrepareContext, SessionProfilePrepareInputsContext, SessionProfilePrepareLogger, SessionProfilePreparer, SessionProfilePreparers,
    session_profile_preparers,
};
use super::service::{SessionProfilePrepareStatusSource, SessionProfileRevisionRef, SessionProfileServiceEvents};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_api_5::api_pkg::{
    AGENT_PROFILE_AGENT_LABELS, SESSION_PROFILE_AGENTS, SESSION_PROFILES_CHANNEL, SessionProfileAgentId, SessionProfileErrorCode,
    SessionProfileEventType, SessionProfilePrepareState, SessionProfilePrepareStatus, SessionProfilePrepareStatusResponse,
};
use orq_config_3::config_pkg::{
    SESSION_PROFILE_PREPARED_CURRENT_FILE, SESSION_PROFILE_SHARED_ACCOUNT_KEY, SESSION_PROFILE_SYSTEM_ACCOUNT_KEY, session_profile_account_key,
    session_profile_prepared_key_dir, session_profile_prepared_profile_dir, session_profile_prepared_root_dir, session_profile_staging_dir,
};
use orq_root_3::broadcaster::EventPublisher;
use orq_root_3::session_profiles::errors::{SessionProfileError, session_profile_errors};
use orq_root_3::session_profiles::resolve::{ResolvedAgentProfile, SessionProfileSource, resolve_for_agent};
use orq_session_profiles_1::session_profiles::store::{SessionProfileReader, SessionProfileStore, StoredSessionProfile};
use rt::abort::AbortController;
use rt::crypto::{random_hex, random_uuid, sha256_hex};
use rt::date::Date;
use rt::events::{Emitter, Subscription};
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json;
use rt::num::to_string_radix;
use rt::path::{dirname, join, resolve};
use rt::str16;
use rt::time::{Timer, set_interval};
use rt::{Deferred, Promise};
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};

pub const SESSION_PROFILE_PREPARE_CONCURRENCY: usize = 2;
/// How long a dir handed out by `ensure_ready` is protected from GC without a lease (launch in progress).
pub const SESSION_PROFILE_HANDOUT_GRACE_MS: i64 = 10 * 60_000;
/// The slow periodic GC pass after `start()`: collects what no trigger would, the leased versions of a deleted profile (no publish ever runs for
/// it again) once their sessions end.
pub const SESSION_PROFILE_GC_INTERVAL_MS: i64 = 60 * 60_000;
const DIR_MODE: i64 = 0o700;
const MAX_REASON_LENGTH: usize = 600;

/// `v-<12 hex of the fingerprint>-<base36 ms time>-<8 hex random>`.
fn is_version_name(name: &str) -> bool {
    rt::re!(r"^v-[0-9a-f]{12}-[0-9a-z]+-[0-9a-f]{8}$").test(name)
}

fn current_tmp_prefix() -> String {
    format!(".{SESSION_PROFILE_PREPARED_CURRENT_FILE}.")
}

/// What a launch gets from [`SessionProfileLifecycle::ensure_ready`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionProfileReady {
    pub profile_id: String,
    pub agent: SessionProfileAgentId,
    pub account_key: String,
    /// The profile revision the dir was prepared from (= `HostThreadProfile.revision`).
    pub revision: String,
    /// The current VERSION dir, `session_profile_prepared_dir(…, version)` (= `HostThreadProfile.preparedDir`).
    pub prepared_dir: String,
}

/// Which prepared version dirs live provider sessions use right now. Implemented by the launch plumbing (the agent host reports
/// `HostThreadProfile.preparedDir` of every live provider session); without it the lifecycle never removes a non-current version.
#[async_trait(?Send)]
pub trait PreparedDirLeases {
    /// Absolute versioned prepared dirs in use. An error = unknown: GC removes nothing.
    async fn in_use(&self) -> rt::Result<IndexSet<String>>;
    /// False while `in_use()` cannot answer yet for an expected reason: the agent host is not adopted (daemon boot) or is being replaced. A GC
    /// pass then skips quietly: the [`on_available`](Self::on_available) edge runs it again. Default: always ask `in_use()`.
    fn available(&self) -> bool {
        true
    }
    /// Calls `listener` whenever `in_use()` may answer again after it could not (the agent host became healthy, or another host instance took
    /// over), until the subscription's `off()`. The lifecycle runs a GC pass then: the boot pass runs before the host is adopted and so removes
    /// nothing. Default: never.
    fn on_available(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        None
    }
}

/// The store reads the lifecycle takes (TS `Pick<SessionProfileStore, "read" | "readSource" | "list">`).
#[async_trait(?Send)]
pub trait SessionProfileSourceReader: SessionProfileReader {
    /// See [`SessionProfileStore::read_source`]: WITH secret values.
    async fn read_source(&self, profile_id: &str) -> rt::Result<SessionProfileSource>;
}
#[async_trait(?Send)]
impl SessionProfileSourceReader for SessionProfileStore {
    async fn read_source(&self, profile_id: &str) -> rt::Result<SessionProfileSource> {
        SessionProfileStore::read_source(self, profile_id).await
    }
}

/// A per-agent answer read at each use (the default account, the CLI's version or binary).
pub type AgentLookup = Rc<dyn Fn(SessionProfileAgentId) -> Option<String>>;

/// `(agent, account id)` → the managed account's home.
pub type AccountHomeLookup = Rc<dyn Fn(SessionProfileAgentId, &str) -> Option<String>>;

/// Built with [`SessionProfileLifecycleOptions::new`], then the optional fields by struct update.
#[derive(Clone)]
pub struct SessionProfileLifecycleOptions {
    pub appdir: String,
    pub store: Rc<dyn SessionProfileSourceReader>,
    /// The daemon user's own agent homes (`resolve_agent_homes`).
    pub system_homes: AgentHomes,
    /// A managed account's home; `None` when the account does not exist (or is another agent's).
    pub account_home: AccountHomeLookup,
    /// The agent family's default account (`None` = System); the account a new profile is prepared for.
    pub default_account_id: Option<AgentLookup>,
    /// The installed CLI's version (registry), part of the fingerprint.
    pub cli_version: Option<AgentLookup>,
    /// Settles once the daemon's boot has asked the CLI for its version. A job waits for it: in TS the version is there by the time
    /// `start()` runs, this daemon boots faster than a CLI answers `--version`, and a fingerprint without the version would prepare every
    /// current profile again at each start.
    pub cli_version_detected: Option<Rc<dyn Fn(SessionProfileAgentId) -> Promise<()>>>,
    /// The installed CLI's absolute binary (registry), handed to preparers that run it (`ctx.cli_bin`).
    pub cli_bin: Option<AgentLookup>,
    /// Default: `session_profile_preparers()`.
    pub preparers: Option<SessionProfilePreparers>,
    /// Preparations running at once across keys (at least 1). Default: [`SESSION_PROFILE_PREPARE_CONCURRENCY`].
    pub concurrency: Option<usize>,
    /// Default: the console.
    pub logger: Option<Rc<dyn SessionProfilePrepareLogger>>,
    /// Default: the wall clock.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// Leases on prepared version dirs; absent = never remove a non-current version.
    pub leases: Option<Rc<dyn PreparedDirLeases>>,
    /// Overrides [`SESSION_PROFILE_HANDOUT_GRACE_MS`].
    pub handout_grace_ms: Option<i64>,
    /// Overrides [`SESSION_PROFILE_GC_INTERVAL_MS`].
    pub gc_interval_ms: Option<i64>,
}
impl SessionProfileLifecycleOptions {
    /// The required fields; every optional one `None`.
    pub fn new(
        appdir: impl Into<String>,
        store: Rc<dyn SessionProfileSourceReader>,
        system_homes: AgentHomes,
        account_home: AccountHomeLookup,
    ) -> Self {
        Self {
            appdir: appdir.into(),
            store,
            system_homes,
            account_home,
            default_account_id: None,
            cli_version: None,
            cli_version_detected: None,
            cli_bin: None,
            preparers: None,
            concurrency: None,
            logger: None,
            now: None,
            leases: None,
            handout_grace_ms: None,
            gc_interval_ms: None,
        }
    }
}

/// The lifecycle's emitter (a clone shares it).
#[derive(Clone, Default)]
pub struct SessionProfileLifecycleEvents {
    pub prepare_status: Emitter<SessionProfilePrepareStatusResponse>,
}

type Outcome = Result<SessionProfileReady, SessionProfileError>;

struct QueuedJob {
    promise: Promise<Outcome>,
    /// Re-run a preparation that failed for the same fingerprint (a launch asked, not a trigger).
    retry_failed: Cell<bool>,
}

struct KeyFailure {
    fingerprint: String,
    error: SessionProfileError,
}

struct KeyState {
    id: String,
    profile_id: String,
    agent: SessionProfileAgentId,
    account_key: String,
    /// The managed account (`per_account` only); `None` = System or a shared key.
    account_id: Option<String>,
    /// `session_profile_prepared_key_dir(…)`: the pointer and the versions.
    key_dir: String,
    state: Cell<SessionProfilePrepareState>,
    reason: RefCell<Option<String>>,
    updated_at: RefCell<String>,
    /// The revision on disk as last seen (ready dirs only).
    ready_revision: RefCell<Option<String>>,
    failure: RefCell<Option<KeyFailure>>,
    /// `mark_stale`: the next job prepares even if the fingerprint matches.
    force_stale: Cell<bool>,
    /// Tail of this key's chain of jobs and GC passes.
    tail: RefCell<Promise<()>>,
    /// Jobs queued or running.
    pending: Cell<usize>,
    /// Preparations finished, either way (not checks).
    finished: Cell<usize>,
    queued: RefCell<Option<Rc<QueuedJob>>>,
}
impl KeyState {
    /// Runs `work` once everything chained before it has settled: never before the caller's current step ends, as a promise callback.
    fn chain<T: Clone + 'static>(&self, work: impl Future<Output = T> + 'static) -> Promise<T> {
        let settled = Deferred::new();
        let previous = self.tail.replace(settled.promise());
        rt::spawn(async move {
            previous.await;
            rt::promise::tick().await;
            let value = work.await;
            settled.resolve(());
            value
        })
    }
}

#[derive(Clone)]
struct KnownProfile {
    revision: String,
    updated_at: String,
}

/// What the live sessions leased when it was read.
#[derive(Clone)]
struct LeaseSnapshot {
    dirs: Rc<HashSet<String>>,
    at: i64,
}

/// The preparation lifecycle, shared as the `Rc` [`new`](Self::new) answers. Its jobs are spawned with their own `Rc`, so a preparation finishes
/// even when the caller drops the future that asked for it.
pub struct SessionProfileLifecycle {
    pub events: SessionProfileLifecycleEvents,
    options: SessionProfileLifecycleOptions,
    preparers: SessionProfilePreparers,
    logger: Rc<dyn SessionProfilePrepareLogger>,
    now: Rc<dyn Fn() -> Date>,
    slots: Slots,
    keys: RefCell<IndexMap<String, Rc<KeyState>>>,
    /// Last known revision and update time per profile (for status answers and events).
    profiles: RefCell<HashMap<String, KnownProfile>>,
    /// Profiles being (or already) removed: nothing new is scheduled for them.
    deleted: RefCell<HashSet<String>>,
    /// Version dirs answered by `ensure_ready` → when their grace ends (ms).
    handed_out: RefCell<HashMap<String, i64>>,
    grace_ms: i64,
    abort: AbortController,
    detach: RefCell<Option<Subscription>>,
    /// `start()`'s periodic GC timer and leases subscription, undone by `stop()`.
    gc_timer: RefCell<Option<Timer>>,
    unsubscribe_leases: RefCell<Option<Subscription>>,
    stopped: Cell<bool>,
    this: Weak<Self>,
}
impl SessionProfileLifecycle {
    /// `new SessionProfileLifecycle(options)`. Does no I/O.
    pub fn new(options: SessionProfileLifecycleOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            events: SessionProfileLifecycleEvents::default(),
            preparers: options.preparers.clone().unwrap_or_else(session_profile_preparers),
            logger: options.logger.clone().unwrap_or_else(|| Rc::new(ConsoleLogger)),
            now: options.now.clone().unwrap_or_else(|| Rc::new(Date::now)),
            slots: Slots::new(options.concurrency.unwrap_or(SESSION_PROFILE_PREPARE_CONCURRENCY).max(1)),
            keys: RefCell::default(),
            profiles: RefCell::default(),
            deleted: RefCell::default(),
            handed_out: RefCell::default(),
            grace_ms: options.handout_grace_ms.unwrap_or(SESSION_PROFILE_HANDOUT_GRACE_MS),
            abort: AbortController::new(),
            detach: RefCell::default(),
            gc_timer: RefCell::default(),
            unsubscribe_leases: RefCell::default(),
            stopped: Cell::new(false),
            options,
            this: this.clone(),
        })
    }

    // API

    /// The prepared dir of the profile's CURRENT revision for this agent (and account, for a `per_account` agent; `account_id` `None`/""/"system" =
    /// System). Waits for a preparation in flight; prepares now when missing or stale. Fails with a `SessionProfileError`:
    /// `PROFILE_UNSUPPORTED_AGENT` (no preparer), `PROFILE_NOT_FOUND` (deleted profile: the launch falls back to Global with a notice, spec §5.6),
    /// `PROFILE_NOT_READY` (preparation failed, the account is gone, or the daemon is stopping; the message is the reason). Never a Global
    /// fallback.
    pub async fn ensure_ready(&self, profile_id: &str, agent: SessionProfileAgentId, account_id: Option<&str>) -> rt::Result<SessionProfileReady> {
        let Some(preparer) = self.preparer_of(agent) else {
            return Err(session_profile_errors::unsupported_agent(AGENT_PROFILE_AGENT_LABELS[agent]).into());
        };
        if self.stopped.get() {
            return Err(stopping().into());
        }
        if self.is_deleted(profile_id) {
            return Err(session_profile_errors::not_found(profile_id).into());
        }
        let state = self.key_state(profile_id, agent, account_id, preparer.per_account())?;
        // A preparation that ran while this launch waited is its answer; otherwise a failure is retried once.
        let finished = state.finished.get();
        if state.pending.get() > 0 {
            let tail = state.tail.borrow().clone();
            tail.await;
        }
        Ok(self.schedule(&state, state.finished.get() == finished).await?)
    }

    /// Each agent's preparation state of the profile (see the module header for the aggregation).
    pub fn status(&self, profile_id: &str) -> Vec<SessionProfilePrepareStatus> {
        let known = self.profiles.borrow().get(profile_id).cloned();
        match known {
            Some(KnownProfile { revision, updated_at }) => self.status_for(profile_id, Some(&revision), &updated_at),
            None => self.status_for(profile_id, None, &self.now_iso()),
        }
    }

    /// For `SessionProfileServiceOptions::prepare_status`. The answer keeps the lifecycle alive.
    pub fn prepare_status_source(&self) -> SessionProfilePrepareStatusSource {
        let this = self.this();
        Rc::new(move |SessionProfileRevisionRef { profile_id, revision, updated_at }| {
            this.note_profile(profile_id, revision, updated_at);
            this.status_for(profile_id, Some(revision), updated_at)
        })
    }

    /// Forces a fresh preparation of one key (e.g. Codex's launcher found the prepared home's state DB missing, spec §6.2) in the background; the
    /// next `ensure_ready` waits for it.
    pub fn mark_stale(&self, profile_id: &str, agent: SessionProfileAgentId, account_id: Option<&str>) {
        let Some(preparer) = self.preparer_of(agent) else { return };
        if self.stopped.get() || self.is_deleted(profile_id) {
            return;
        }
        let Ok(state) = self.key_state(profile_id, agent, account_id, preparer.per_account()) else { return };
        state.force_stale.set(true);
        self.schedule(&state, true).detach();
    }

    /// The agent's Global config files changed: re-check its keys (only those whose inputs moved re-prepare).
    pub fn global_config_changed(&self, agent: SessionProfileAgentId) {
        if self.stopped.get() {
            return;
        }
        for state in self.keys_where(|state| state.agent == agent) {
            self.schedule(&state, false).detach();
        }
    }

    /// Subscribes to the profile service's `changed` / `deleted`, until the answer's `off()` or `stop()`.
    pub fn attach(&self, events: &SessionProfileServiceEvents) -> Subscription {
        let this = self.this();
        let changed = events.changed.on(move |payload| this.on_changed(&payload.profile_id, &payload.revision));
        let this = self.this();
        let deleted = events.deleted.on(move |payload| rt::spawn(this.clone().on_deleted(payload.profile_id.clone())).detach());
        let detach = Subscription::new(move || {
            changed.off();
            deleted.off();
        });
        *self.detach.borrow_mut() = Some(detach.clone());
        detach
    }

    /// Daemon boot: empties the staging root (leftovers of an interrupted preparation), registers the current versions on disk (dropping the
    /// pointers of deleted profiles), checks every profile's keys and seeds its default ones in the background (stale or missing: re-prepared),
    /// then collects garbage in the background (a legacy unversioned key dir counts as stale).
    pub async fn start(&self) -> rt::Result<()> {
        let staging = session_profile_staging_dir(&self.options.appdir);
        fs::rm(&staging, RmOptions::RECURSIVE_FORCE).await?;
        fs::mkdir(&staging, MkdirOptions::RECURSIVE.mode(DIR_MODE)).await?;
        let profiles = self.options.store.list().await?.profiles;
        let existing: IndexSet<String> = profiles.iter().map(|profile| profile.manifest.id.clone()).collect();
        for StoredSessionProfile { manifest, .. } in &profiles {
            self.note_profile(&manifest.id, &manifest.revision.to_string(), &manifest.updated_at);
        }
        self.scan_prepared(&existing).await;
        for profile_id in &existing {
            self.refresh_profile(profile_id);
        }
        if self.stopped.get() {
            return Ok(());
        }
        // The boot pass usually finds no host to ask (it is adopted later): collect again once it can answer, and every hour for what no
        // publish or delete will trigger again.
        self.stop_following_leases();
        if let Some(leases) = &self.options.leases {
            let this = self.this();
            let subscription = leases.on_available(Rc::new(move || this.gc().detach()));
            *self.unsubscribe_leases.borrow_mut() = subscription;
        }
        if self.gc_timer.borrow().is_none() {
            let this = self.this();
            let interval = self.options.gc_interval_ms.unwrap_or(SESSION_PROFILE_GC_INTERVAL_MS);
            *self.gc_timer.borrow_mut() = Some(set_interval(interval, move || this.gc().detach()).unref());
        }
        self.gc().detach();
        Ok(())
    }

    /// One GC pass over every key on disk, started now whether or not the answer is awaited: removes each non-current version (and legacy key-dir
    /// content) that no live session leases, then empty dirs. See the module header for the rule. Failures are only logged.
    pub fn gc(&self) -> Promise<()> {
        if self.stopped.get() {
            return Promise::resolved(());
        }
        rt::spawn(self.this().collect(None))
    }

    /// Stops scheduling, aborts preparations in flight (`ctx.signal`) and detaches from the service.
    pub fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        let detach = self.detach.borrow().clone();
        if let Some(detach) = detach {
            detach.off();
        }
        self.stop_following_leases();
        let timer = self.gc_timer.borrow_mut().take();
        if let Some(timer) = timer {
            timer.clear();
        }
        self.abort.abort();
    }

    fn stop_following_leases(&self) {
        let subscription = self.unsubscribe_leases.borrow_mut().take();
        if let Some(subscription) = subscription {
            subscription.off();
        }
    }

    // Triggers

    fn on_changed(&self, profile_id: &str, revision: &str) {
        if self.stopped.get() || self.is_deleted(profile_id) {
            return;
        }
        self.note_profile(profile_id, revision, &self.now_iso());
        self.refresh_profile(profile_id);
    }

    /// Seeds the profile's default keys and (re)checks every known key of it in the background.
    fn refresh_profile(&self, profile_id: &str) {
        for &agent in SESSION_PROFILE_AGENTS {
            let Some(preparer) = self.preparer_of(agent) else { continue };
            let per_account = preparer.per_account();
            let account_id = self.options.default_account_id.as_ref().filter(|_| per_account).and_then(|default| default(agent));
            if let Err(error) = self.key_state(profile_id, agent, account_id.as_deref(), per_account) {
                self.logger.warn(&format!("Agent Profiles: cannot prepare profile {profile_id} for {agent}: {}", error.message));
            }
        }
        for state in self.keys_where(|state| state.profile_id == profile_id) {
            self.schedule(&state, false).detach();
        }
    }

    async fn on_deleted(self: Rc<Self>, profile_id: String) {
        if !self.deleted.borrow_mut().insert(profile_id.clone()) {
            return;
        }
        let states = self.keys_where(|state| state.profile_id == profile_id);
        let tails: Vec<_> = states.iter().map(|state| state.tail.borrow().clone()).collect();
        rt::promise::all_settled(tails).await;
        for state in &states {
            self.keys.borrow_mut().shift_remove(&state.id);
        }
        self.profiles.borrow_mut().remove(&profile_id);
        self.drop_profile(&profile_id, true).await;
    }

    /// Registers the current version of every key on disk; drops the pointers of deleted profiles.
    async fn scan_prepared(&self, existing: &IndexSet<String>) {
        let root = session_profile_prepared_root_dir(&self.options.appdir);
        for profile_id in list_dirs(&root).await {
            if !existing.contains(&profile_id) {
                self.drop_profile(&profile_id, false).await;
                continue;
            }
            for agent_name in list_dirs(&join(&[&root, &profile_id])).await {
                let Some(agent) = SessionProfileAgentId::from_name(&agent_name) else { continue };
                let Some(preparer) = self.preparer_of(agent) else { continue };
                let per_account = preparer.per_account();
                for account_key in list_dirs(&join(&[&root, &profile_id, &agent_name])).await {
                    if per_account == (account_key == SESSION_PROFILE_SHARED_ACCOUNT_KEY) {
                        continue;
                    }
                    let account_id = Some(account_key.as_str()).filter(|key| *key != SESSION_PROFILE_SYSTEM_ACCOUNT_KEY);
                    let Ok(state) = self.key_state(&profile_id, agent, account_id, per_account) else { continue };
                    let Some(current) = read_current_version(&state.key_dir).await else { continue };
                    let Some(manifest) = read_manifest_if_any(&join(&[&state.key_dir, &current])).await else { continue };
                    if manifest.profile_id == profile_id && manifest.agent() == agent && manifest.account_key == account_key {
                        state.state.set(SessionProfilePrepareState::Ready);
                        *state.ready_revision.borrow_mut() = Some(manifest.revision);
                        *state.updated_at.borrow_mut() = manifest.prepared_at;
                    }
                }
            }
        }
    }

    /// A deleted profile: removes every key's pointer (no launch can pick a version any more), then collects its versions (`collect` false at
    /// boot: `start()` runs a full pass afterwards).
    async fn drop_profile(&self, profile_id: &str, collect: bool) {
        let dropped = async {
            let key_dirs = list_key_dirs(&session_profile_prepared_profile_dir(&self.options.appdir, profile_id)?, 1).await;
            for key_dir in &key_dirs {
                fs::rm(&join(&[key_dir, SESSION_PROFILE_PREPARED_CURRENT_FILE]), RmOptions::FORCE).await?;
            }
            Ok::<_, rt::Error>(key_dirs)
        };
        match dropped.await {
            Ok(key_dirs) if collect => self.this().collect(Some(key_dirs)).await,
            Ok(_) => {}
            Err(error) => {
                let message = format!("Agent Profiles: removing the prepared dirs of deleted profile {profile_id} failed: {}", error.message());
                self.logger.warn(&message);
            }
        }
    }

    // Jobs

    fn schedule(&self, state: &Rc<KeyState>, retry_failed: bool) -> Promise<Outcome> {
        if self.stopped.get() {
            return Promise::resolved(Err(stopping()));
        }
        if self.is_deleted(&state.profile_id) {
            return Promise::resolved(Err(session_profile_errors::not_found(&state.profile_id)));
        }
        if let Some(queued) = &*state.queued.borrow() {
            queued.retry_failed.set(queued.retry_failed.get() || retry_failed);
            return queued.promise.clone();
        }
        let done = Deferred::new();
        let promise = done.promise();
        let job = Rc::new(QueuedJob { promise: promise.clone(), retry_failed: Cell::new(retry_failed) });
        state.pending.set(state.pending.get() + 1);
        *state.queued.borrow_mut() = Some(job.clone());
        let (this, key) = (self.this(), state.clone());
        state
            .chain(async move {
                key.queued.borrow_mut().take_if(|queued| Rc::ptr_eq(queued, &job));
                let outcome = this.run_job(&key, job.retry_failed.get()).await;
                key.pending.set(key.pending.get() - 1);
                done.resolve(outcome);
            })
            .detach();
        promise
    }

    async fn run_job(&self, state: &Rc<KeyState>, retry_failed: bool) -> Outcome {
        if let Some(detected) = &self.options.cli_version_detected {
            detected(state.agent).await;
        }
        if self.stopped.get() {
            return Err(stopping());
        }
        let Some(preparer) = self.preparer_of(state.agent) else {
            return Err(session_profile_errors::unsupported_agent(AGENT_PROFILE_AGENT_LABELS[state.agent]));
        };

        let mut account_home = None;
        if preparer.per_account() {
            account_home = match &state.account_id {
                None => Some(system_home(&self.options.system_homes, state.agent)),
                Some(account_id) => (self.options.account_home)(state.agent, account_id),
            };
            if account_home.is_none() {
                // The account was removed: forget its prepared dir (a launch for it is refused).
                self.forget(state).await;
                let account_id = state.account_id.as_deref().unwrap_or("null");
                return Err(session_profile_errors::not_ready(format!("The account \"{account_id}\" no longer exists.")));
            }
        }

        let revision = match self.options.store.read(&state.profile_id).await {
            Ok(StoredSessionProfile { manifest, .. }) => {
                let revision = manifest.revision.to_string();
                self.note_profile(&state.profile_id, &revision, &manifest.updated_at);
                revision
            }
            Err(error) => {
                if let Some(refusal) = error.downcast_ref::<SessionProfileError>()
                    && refusal.code == SessionProfileErrorCode::ProfileNotFound
                {
                    self.forget(state).await;
                    return Err(refusal.clone());
                }
                return Err(self.fail(state, None, &error, None));
            }
        };

        let inputs_ctx = SessionProfilePrepareInputsContext {
            agent: state.agent,
            account_key: state.account_key.clone(),
            account_home,
            system_homes: self.options.system_homes.clone(),
            appdir: self.options.appdir.clone(),
        };
        let fingerprint = self.fingerprint(&*preparer, &inputs_ctx, &revision).await;
        let current_dir = read_current_version(&state.key_dir).await.map(|current| join(&[&state.key_dir, &current]));
        if !state.force_stale.get() {
            if let Some(dir) = &current_dir
                && let Some(manifest) = read_manifest_if_any(dir).await
                && matches(&manifest, state, &revision, &fingerprint)
            {
                let Some(unusable) = unusable_reason(&*preparer, dir).await else {
                    *state.failure.borrow_mut() = None;
                    self.set_state(state, SessionProfilePrepareState::Ready, None, Some(&revision));
                    return Ok(self.ready(state, &revision, dir));
                };
                // Current but not launchable (Codex: its state DB is gone): a new version, never this one.
                self.logger.warn(&format!(
                    "Agent Profiles: the prepared {} dir of profile {} ({}) cannot be used ({unusable}); preparing it again.",
                    state.agent, state.profile_id, state.account_key
                ));
            }
            if !retry_failed
                && let Some(failure) = state.failure.borrow().as_ref().filter(|failure| failure.fingerprint == fingerprint)
            {
                return Err(failure.error.clone());
            }
        }

        self.slots.acquire().await;
        let outcome =
            if self.stopped.get() { Err(stopping()) } else { self.prepare(state, &*preparer, inputs_ctx, fingerprint, current_dir).await };
        self.slots.release();
        outcome
    }

    async fn prepare(
        &self,
        state: &Rc<KeyState>,
        preparer: &dyn SessionProfilePreparer,
        inputs_ctx: SessionProfilePrepareInputsContext,
        expected_fingerprint: String,
        previous_prepared_dir: Option<String>,
    ) -> Outcome {
        // A `mark_stale` from now on asks for another preparation after this one.
        let forced = state.force_stale.replace(false);
        self.set_state(state, SessionProfilePrepareState::Preparing, None, None);
        let mut resolved = None;
        let mut fingerprint = expected_fingerprint;
        let staging_root = session_profile_staging_dir(&self.options.appdir);
        let staging_name = format!("{}.{}.{}.{}", state.profile_id, state.agent, state.account_key, random_uuid());
        let staging_dir = join(&[&staging_root, &staging_name]);
        let attempt = async {
            let source = self.options.store.read_source(&state.profile_id).await?;
            let profile = &*resolved.insert(resolve_for_agent(&source, state.agent));
            // The profile may have moved since the check: the dir is for what was actually read.
            let moved = self.profiles.borrow().get(&state.profile_id).is_none_or(|known| known.revision != source.revision);
            if moved {
                self.note_profile(&state.profile_id, &source.revision, &self.now_iso());
            }
            fingerprint = self.fingerprint(preparer, &inputs_ctx, &source.revision).await;
            let version = new_version_name(&fingerprint, (self.now)());
            fs::mkdir(&staging_root, MkdirOptions::RECURSIVE.mode(DIR_MODE)).await?;
            fs::mkdir(&staging_dir, MkdirOptions::new().mode(DIR_MODE)).await?;
            let SessionProfilePrepareInputsContext { agent, account_key, account_home, system_homes, appdir } = inputs_ctx;
            let ctx = SessionProfilePrepareContext {
                resolved: profile.clone(),
                agent,
                account_key,
                account_home,
                system_homes,
                staging_dir: staging_dir.clone(),
                prepared_dir: join(&[&state.key_dir, &version]),
                previous_prepared_dir,
                appdir,
                cli_bin: self.options.cli_bin.as_ref().and_then(|cli_bin| cli_bin(state.agent)),
                logger: self.logger.clone(),
                signal: Some(self.abort.signal()),
            };
            let agent_section = preparer.prepare(&ctx).await?;
            preparer.validate(&ctx).await?;
            if self.stopped.get() {
                return Err(rt::Error::new("The daemon is stopping."));
            }
            let manifest = PreparedManifest {
                profile_id: state.profile_id.clone(),
                revision: source.revision.clone(),
                account_key: state.account_key.clone(),
                prepared_at: self.now_iso(),
                fingerprint: Some(fingerprint.clone()),
                agent_section,
                extra: Default::default(),
            };
            write_prepared_manifest(&staging_dir, &manifest).await?;
            publish(&staging_dir, &state.key_dir, &version).await?;
            Ok((source.revision, version, ctx.prepared_dir))
        };
        match attempt.await {
            Ok((revision, version, prepared_dir)) => {
                state.finished.set(state.finished.get() + 1);
                *state.failure.borrow_mut() = None;
                self.set_state(state, SessionProfilePrepareState::Ready, None, Some(&revision));
                self.logger.info(&format!(
                    "Agent Profiles: prepared profile {} r{revision} for {} ({}) as {version}.",
                    state.profile_id, state.agent, state.account_key
                ));
                // The previous version (or legacy content) goes once no session leases it, after this job.
                rt::spawn(self.this().collect(Some(vec![state.key_dir.clone()]))).detach();
                Ok(self.ready(state, &revision, &prepared_dir))
            }
            Err(error) => {
                let _ = fs::rm(&staging_dir, RmOptions::RECURSIVE_FORCE).await;
                state.force_stale.set(state.force_stale.get() || forced);
                state.finished.set(state.finished.get() + 1);
                Err(self.fail(state, Some(fingerprint), &error, resolved.as_ref()))
            }
        }
    }

    /// Records a failed attempt (reason redacted) and answers it.
    fn fail(
        &self,
        state: &Rc<KeyState>,
        fingerprint: Option<String>,
        error: &rt::Error,
        resolved: Option<&ResolvedAgentProfile>,
    ) -> SessionProfileError {
        let reason = redact(error.message(), resolved);
        let failure = session_profile_errors::not_ready(reason.clone());
        if let Some(fingerprint) = fingerprint {
            *state.failure.borrow_mut() = Some(KeyFailure { fingerprint, error: failure.clone() });
        }
        self.set_state(state, SessionProfilePrepareState::Failed, Some(&reason), None);
        self.logger.warn(&format!(
            "Agent Profiles: preparing profile {} for {} ({}) failed: {reason}",
            state.profile_id, state.agent, state.account_key
        ));
        failure
    }

    /// Drops a key whose account or profile is gone (only when nothing else is queued on it): its pointer now, its versions once no session
    /// leases them. Runs inside the key's job.
    async fn forget(&self, state: &Rc<KeyState>) {
        if state.pending.get() > 1 || state.queued.borrow().is_some() {
            return;
        }
        if self.is_registered(state) {
            self.keys.borrow_mut().shift_remove(&state.id);
        }
        let _ = fs::rm(&join(&[&state.key_dir, SESSION_PROFILE_PREPARED_CURRENT_FILE]), RmOptions::FORCE).await;
        rt::spawn(self.this().collect(Some(vec![state.key_dir.clone()]))).detach();
        self.emit_status(&state.profile_id);
    }

    // Garbage collection

    /// One GC pass over `key_dirs` (every key dir on disk when `None`). The leases are read once, before any key is locked (a slow host never
    /// holds up a launch); dirs handed out since are protected by their grace. Each key is collected inside its job chain when it has one, and a
    /// key reached once the snapshot is older than the handout grace (it waited behind a slow preparation) reads the leases again first: a dir
    /// handed out after the snapshot may have lost its grace by then while a session holds it. A failed re-read leaves that key alone.
    /// Every step handles its own failure, so the pass has none.
    async fn collect(self: Rc<Self>, key_dirs: Option<Vec<String>>) {
        let Some(leases) = self.options.leases.clone() else { return };
        // Not knowable yet (no healthy host): nothing is removed, and `on_available` collects again.
        if !leases.available() {
            return;
        }
        let snapshot = match self.read_leases(&*leases).await {
            Ok(snapshot) => Rc::new(RefCell::new(snapshot)),
            Err(error) => {
                let message = format!("Agent Profiles: cannot tell which prepared dirs are in use, keeping them all: {}", error.message());
                self.logger.warn(&message);
                return;
            }
        };
        let dirs = match key_dirs {
            Some(key_dirs) => key_dirs,
            None => list_key_dirs(&session_profile_prepared_root_dir(&self.options.appdir), 2).await,
        };
        for key_dir in dirs {
            if self.stopped.get() {
                return;
            }
            let state = self.keys.borrow().values().find(|state| state.key_dir == key_dir).cloned();
            let run = self.clone().collect_leased(key_dir, leases.clone(), snapshot.clone());
            match state {
                // No job can publish here: the profile is gone, or the agent/key kind has no preparer.
                None => run.await,
                Some(state) => state.chain(run).await,
            }
        }
    }

    async fn read_leases(&self, leases: &dyn PreparedDirLeases) -> rt::Result<LeaseSnapshot> {
        let at = self.now_ms();
        let dirs = leases.in_use().await?.iter().map(|path| resolve(&[path])).collect();
        Ok(LeaseSnapshot { dirs: Rc::new(dirs), at })
    }

    /// [`collect`](Self::collect)'s step for one key.
    async fn collect_leased(self: Rc<Self>, key_dir: String, leases: Rc<dyn PreparedDirLeases>, snapshot: Rc<RefCell<LeaseSnapshot>>) {
        let read_at = snapshot.borrow().at;
        if self.now_ms() - read_at > self.grace_ms {
            match self.read_leases(&*leases).await {
                Ok(fresh) => *snapshot.borrow_mut() = fresh,
                Err(error) => {
                    let message =
                        format!("Agent Profiles: cannot tell which prepared dirs are in use, keeping {key_dir}: {}", error.message());
                    self.logger.warn(&message);
                    return;
                }
            }
        }
        let leased = snapshot.borrow().dirs.clone();
        self.collect_key(&key_dir, &leased).await;
    }

    /// Removes the key's unleased non-current versions, stale pointer temp files and unleased legacy content.
    async fn collect_key(&self, key_dir: &str, leased: &HashSet<String>) {
        let Ok(entries) = fs::readdir_types(key_dir).await else { return };
        let current = read_current_version(key_dir).await;
        let kept = |dir: &str| leased.contains(dir) || self.handed_out.borrow().get(dir).copied().unwrap_or(0) > self.now_ms();
        let mut legacy = Vec::new();
        for entry in entries {
            let path = join(&[key_dir, &entry.name]);
            if entry.name == SESSION_PROFILE_PREPARED_CURRENT_FILE {
                continue;
            }
            if entry.name.starts_with(&current_tmp_prefix()) {
                let _ = fs::rm(&path, RmOptions::FORCE).await;
            } else if is_version_name(&entry.name) && entry.is_directory() {
                if current.as_ref() == Some(&entry.name) || kept(&path) {
                    continue;
                }
                self.remove(&path).await;
            } else {
                legacy.push(entry.name);
            }
        }
        // The pre-versioning layout: the key dir itself was the prepared dir (a chat may run in it). Its manifest goes last.
        if !legacy.is_empty() && !kept(key_dir) {
            legacy.sort_by_key(|name| name == PREPARED_MANIFEST_FILE);
            for name in &legacy {
                self.remove(&join(&[key_dir, name])).await;
            }
        }
        // Empty dirs up to (not including) the prepared root; `rmdir` refuses a non-empty one.
        let root = session_profile_prepared_root_dir(&self.options.appdir);
        let inside = format!("{root}/");
        let mut dir = key_dir.to_owned();
        while dir != root && dir.starts_with(&inside) && fs::rmdir(&dir).await.is_ok() {
            dir = dirname(&dir);
        }
    }

    async fn remove(&self, path: &str) {
        match fs::rm(path, RmOptions::RECURSIVE_FORCE).await {
            Ok(()) => self.logger.info(&format!("Agent Profiles: removed unused prepared dir {path}.")),
            Err(error) => {
                self.logger.warn(&format!("Agent Profiles: removing the unused prepared dir {path} failed: {}", error.message()));
            }
        }
    }

    async fn fingerprint(&self, preparer: &dyn SessionProfilePreparer, ctx: &SessionProfilePrepareInputsContext, revision: &str) -> String {
        #[derive(Serialize)]
        struct Fingerprint<'a> {
            revision: &'a str,
            preparer: String,
            cli: Option<String>,
            inputs: Vec<(String, String)>,
        }
        let mut paths: Vec<String> = IndexSet::<String>::from_iter(preparer.inputs(ctx)).into_iter().collect();
        rt::sort::sort(&mut paths);
        let inputs = paths.into_iter().map(|path| async move {
            let hash = hash_file(&path).await;
            (path, hash)
        });
        let inputs = rt::promise::all_settled(inputs).await;
        let cli = self.options.cli_version.as_ref().and_then(|cli_version| cli_version(ctx.agent));
        sha256_hex(json::stringify(&Fingerprint { revision, preparer: preparer.version(), cli, inputs }))
    }

    // State and status

    fn this(&self) -> Rc<Self> {
        self.this.upgrade().expect("a lifecycle is only used through its Rc")
    }

    fn now_ms(&self) -> i64 {
        (self.now)().ms().unwrap_or(0)
    }

    fn now_iso(&self) -> String {
        rt::date::iso(self.now_ms())
    }

    fn is_deleted(&self, profile_id: &str) -> bool {
        self.deleted.borrow().contains(profile_id)
    }

    fn keys_where(&self, wanted: impl Fn(&KeyState) -> bool) -> Vec<Rc<KeyState>> {
        self.keys.borrow().values().filter(|state| wanted(state)).cloned().collect()
    }

    fn is_registered(&self, state: &Rc<KeyState>) -> bool {
        self.keys.borrow().get(&state.id).is_some_and(|known| Rc::ptr_eq(known, state))
    }

    fn preparer_of(&self, agent: SessionProfileAgentId) -> Option<Rc<dyn SessionProfilePreparer>> {
        self.preparers[agent].clone()
    }

    /// The key's state, created on first use; `account_id` is only read for a `per_account` preparer. Fails with
    /// `PROFILE_NOT_FOUND`/`INVALID_REQUEST` for ids that cannot be path segments.
    fn key_state(
        &self,
        profile_id: &str,
        agent: SessionProfileAgentId,
        account_id: Option<&str>,
        per_account: bool,
    ) -> Result<Rc<KeyState>, SessionProfileError> {
        let account_key = if per_account {
            session_profile_account_key(account_id).map_err(|_| {
                let id = str16::slice(account_id.unwrap_or("null"), 0, 80);
                session_profile_errors::invalid(format!("\"{id}\" is not a valid account id."))
            })?
        } else {
            SESSION_PROFILE_SHARED_ACCOUNT_KEY.to_owned()
        };
        let key_dir = session_profile_prepared_key_dir(&self.options.appdir, profile_id, agent.as_str(), &account_key)
            .map_err(|_| session_profile_errors::not_found(profile_id))?;
        let id = format!("{profile_id}/{agent}/{account_key}");
        if let Some(state) = self.keys.borrow().get(&id) {
            return Ok(state.clone());
        }
        let state = Rc::new(KeyState {
            id: id.clone(),
            profile_id: profile_id.to_owned(),
            agent,
            account_id: Some(account_key.clone()).filter(|key| per_account && key != SESSION_PROFILE_SYSTEM_ACCOUNT_KEY),
            account_key,
            key_dir,
            state: Cell::new(SessionProfilePrepareState::NotPrepared),
            reason: RefCell::default(),
            updated_at: RefCell::new(self.now_iso()),
            ready_revision: RefCell::default(),
            failure: RefCell::default(),
            force_stale: Cell::new(false),
            tail: RefCell::new(Promise::resolved(())),
            pending: Cell::new(0),
            finished: Cell::new(0),
            queued: RefCell::default(),
        });
        self.keys.borrow_mut().insert(id, state.clone());
        Ok(state)
    }

    fn set_state(&self, state: &Rc<KeyState>, next: SessionProfilePrepareState, reason: Option<&str>, ready_revision: Option<&str>) {
        let reason_moved = state.reason.replace(reason.map(str::to_owned)).as_deref() != reason;
        let state_moved = state.state.replace(next) != next;
        let revision_moved =
            ready_revision.is_some_and(|revision| state.ready_revision.replace(Some(revision.to_owned())).as_deref() != Some(revision));
        if !(state_moved || reason_moved || revision_moved) {
            return;
        }
        *state.updated_at.borrow_mut() = self.now_iso();
        if self.is_registered(state) {
            self.emit_status(&state.profile_id);
        }
    }

    fn emit_status(&self, profile_id: &str) {
        let known = self.profiles.borrow().get(profile_id).cloned();
        let Some(KnownProfile { revision, updated_at }) = known else { return };
        if self.is_deleted(profile_id) {
            return;
        }
        let agents = self.status_for(profile_id, Some(&revision), &updated_at);
        self.events.prepare_status.emit(&SessionProfilePrepareStatusResponse { profile_id: profile_id.to_owned(), revision, agents });
    }

    fn status_for(&self, profile_id: &str, revision: Option<&str>, fallback_updated_at: &str) -> Vec<SessionProfilePrepareStatus> {
        let status = |&agent: &SessionProfileAgentId| {
            let answer =
                |state, reason, updated_at: &str| SessionProfilePrepareStatus { agent, state, reason, updated_at: updated_at.to_owned() };
            if self.preparer_of(agent).is_none() {
                let reason = session_profile_errors::unsupported_agent(AGENT_PROFILE_AGENT_LABELS[agent]).message;
                return answer(SessionProfilePrepareState::NotPrepared, Some(reason), fallback_updated_at);
            }
            let states = self.keys_where(|state| state.profile_id == profile_id && state.agent == agent);
            let updated_ats = states.iter().map(|state| state.updated_at.borrow().clone());
            let Some(updated_at) = updated_ats.reduce(|a, b| if str16::compare(&a, &b).is_gt() { a } else { b }) else {
                return answer(SessionProfilePrepareState::NotPrepared, None, fallback_updated_at);
            };
            let is = |state: &KeyState, wanted| state.state.get() == wanted;
            if let Some(failed) = states.iter().find(|state| is(state, SessionProfilePrepareState::Failed)) {
                let reason = failed.reason.borrow().clone().filter(|reason| !reason.is_empty());
                return answer(SessionProfilePrepareState::Failed, reason, &updated_at);
            }
            if states.iter().any(|state| is(state, SessionProfilePrepareState::Preparing)) {
                return answer(SessionProfilePrepareState::Preparing, None, &updated_at);
            }
            let ready = states.iter().filter(|state| is(state, SessionProfilePrepareState::Ready));
            let stale = ready.clone().next().is_some();
            if ready.clone().any(|state| revision.is_none() || state.ready_revision.borrow().as_deref() == revision) {
                return answer(SessionProfilePrepareState::Ready, None, &updated_at);
            }
            let reason =
                stale.then(|| "Prepared for an older version of the profile; it is prepared again before the next launch.".to_owned());
            answer(SessionProfilePrepareState::NotPrepared, reason, &updated_at)
        };
        SESSION_PROFILE_AGENTS.iter().map(status).collect()
    }

    fn note_profile(&self, profile_id: &str, revision: &str, updated_at: &str) {
        if self.is_deleted(profile_id) {
            return;
        }
        let known = KnownProfile { revision: revision.to_owned(), updated_at: updated_at.to_owned() };
        self.profiles.borrow_mut().insert(profile_id.to_owned(), known);
    }

    /// The launch's answer; the dir is protected from GC for the handout grace (until its session holds a lease).
    fn ready(&self, state: &KeyState, revision: &str, prepared_dir: &str) -> SessionProfileReady {
        let now = self.now_ms();
        let mut handed_out = self.handed_out.borrow_mut();
        handed_out.retain(|_, until| *until > now);
        handed_out.insert(prepared_dir.to_owned(), now + self.grace_ms);
        SessionProfileReady {
            profile_id: state.profile_id.clone(),
            agent: state.agent,
            account_key: state.account_key.clone(),
            revision: revision.to_owned(),
            prepared_dir: prepared_dir.to_owned(),
        }
    }
}

#[async_trait(?Send)]
impl ProfileLaunchLifecycle for SessionProfileLifecycle {
    async fn ensure_ready(&self, profile_id: &str, agent: SessionProfileAgentId, account_id: Option<&str>) -> rt::Result<SessionProfileReady> {
        SessionProfileLifecycle::ensure_ready(self, profile_id, agent, account_id).await
    }
}

/// Every preparation state change to the `/events` bus on `SESSION_PROFILES_CHANNEL`, as `sessionProfile.prepareStatus`.
pub fn publish_session_profile_prepare_events(lifecycle: &SessionProfileLifecycle, broadcaster: Rc<dyn EventPublisher>) {
    lifecycle.events.prepare_status.on(move |payload| {
        broadcaster.publish(SESSION_PROFILES_CHANNEL, SessionProfileEventType::SessionProfilePrepareStatus.as_str(), super::service::payload_value(payload));
    });
}

/// The default logger.
struct ConsoleLogger;
impl SessionProfilePrepareLogger for ConsoleLogger {
    fn info(&self, message: &str) {
        rt::console::info(message);
    }
    fn warn(&self, message: &str) {
        rt::console::warn(message);
    }
}

/// Bounds the preparations running at once: each [`acquire`](Self::acquire) is followed by one [`release`](Self::release), which hands the slot
/// to the next waiter.
struct Slots {
    limit: usize,
    active: Cell<usize>,
    waiting: RefCell<VecDeque<Deferred<()>>>,
}
impl Slots {
    fn new(limit: usize) -> Self {
        Self { limit, active: Cell::new(0), waiting: RefCell::default() }
    }
    async fn acquire(&self) {
        if self.active.get() < self.limit {
            self.active.set(self.active.get() + 1);
            return;
        }
        let turn = Deferred::new();
        self.waiting.borrow_mut().push_back(turn.clone());
        turn.promise().await;
    }
    fn release(&self) {
        let next = self.waiting.borrow_mut().pop_front();
        match next {
            Some(next) => {
                next.resolve(());
            }
            None => self.active.set(self.active.get() - 1),
        }
    }
}

/// The agent's own home for the System account.
fn system_home(homes: &AgentHomes, agent: SessionProfileAgentId) -> String {
    match agent {
        SessionProfileAgentId::Claude => &homes.claude_dir,
        SessionProfileAgentId::Codex => &homes.codex_home,
        SessionProfileAgentId::Grok => &homes.grok_home,
        SessionProfileAgentId::Opencode => &homes.opencode_dir,
    }
    .clone()
}

fn stopping() -> SessionProfileError {
    session_profile_errors::not_ready("The daemon is stopping; the profile cannot be prepared now.")
}

fn matches(manifest: &PreparedManifest, state: &KeyState, revision: &str, fingerprint: &str) -> bool {
    manifest.profile_id == state.profile_id
        && manifest.agent() == state.agent
        && manifest.account_key == state.account_key
        && manifest.revision == revision
        && manifest.fingerprint.as_deref() == Some(fingerprint)
}

async fn read_manifest_if_any(dir: &str) -> Option<PreparedManifest> {
    let text = fs::read_file_to_string(&join(&[dir, PREPARED_MANIFEST_FILE])).await.ok()?;
    parse_prepared_manifest(&json::parse(&text).ok()?).ok()
}

/// A fresh, never-reused version name: the fingerprint's head, the time and randomness.
fn new_version_name(fingerprint: &str, now: Date) -> String {
    format!("v-{}-{}-{}", str16::slice(fingerprint, 0, 12), to_string_radix(now.get_time(), 36), random_hex(4))
}

/// The key's current version name, or `None` (no pointer, unreadable, or not a version name).
pub async fn read_current_version(key_dir: &str) -> Option<String> {
    let text = fs::read_file_to_string(&join(&[key_dir, SESSION_PROFILE_PREPARED_CURRENT_FILE])).await.ok()?;
    let value = json::parse(&text).ok()?;
    value.get("version")?.as_str().filter(|version| is_version_name(version)).map(str::to_owned)
}

/// The preparer's [`SessionProfilePreparer::unusable_reason`] of a current version; an error is a reason too.
async fn unusable_reason(preparer: &dyn SessionProfilePreparer, dir: &str) -> Option<String> {
    preparer.unusable_reason(dir).await.unwrap_or_else(|error| Some(error.message().to_owned()))
}

/// Replaces the key's pointer atomically (temp + rename in the key dir).
async fn write_current_version(key_dir: &str, version: &str) -> rt::Result<()> {
    #[derive(Serialize)]
    struct Pointer<'a> {
        schema: i64,
        version: &'a str,
    }
    let tmp = join(&[key_dir, &format!("{}{}.tmp", current_tmp_prefix(), random_uuid())]);
    let written = async {
        write_new_synced(&tmp, &format!("{}\n", json::stringify(&Pointer { schema: 1, version }))).await?;
        fs::rename(&tmp, &join(&[key_dir, SESSION_PROFILE_PREPARED_CURRENT_FILE])).await
    }
    .await;
    if written.is_err() {
        let _ = fs::rm(&tmp, RmOptions::FORCE).await;
    }
    written
}

/// Publishes a complete staging dir as the key's new version: renamed to a fresh version dir, then the pointer flips to it. A version nobody was
/// told about is removed again if the flip fails.
async fn publish(staging_dir: &str, key_dir: &str, version: &str) -> rt::Result<()> {
    fs::mkdir(key_dir, MkdirOptions::RECURSIVE.mode(DIR_MODE)).await?;
    let target = join(&[key_dir, version]);
    if !fs::lstat(&target).await.is_err_and(|error| error.code() == Some("ENOENT")) {
        return Err(rt::Error::new("A prepared version with that name already exists."));
    }
    fs::rename(staging_dir, &target).await?;
    let flipped = write_current_version(key_dir, version).await;
    if flipped.is_err() {
        let _ = fs::rm(&target, RmOptions::RECURSIVE_FORCE).await;
    }
    flipped
}

/// The dirs `depth + 1` levels below `root` (`prepared/` → key dirs at depth 2; a profile dir → depth 1).
async fn list_key_dirs(root: &str, depth: usize) -> Vec<String> {
    let mut dirs = vec![root.to_owned()];
    for _ in 0..=depth {
        let below = dirs.into_iter().map(|dir| async move {
            let names = list_dirs(&dir).await;
            names.iter().map(|name| join(&[&dir, name])).collect::<Vec<_>>()
        });
        dirs = rt::promise::all_settled(below).await.concat();
    }
    dirs
}

async fn list_dirs(dir: &str) -> Vec<String> {
    let entries = fs::readdir_types(dir).await.unwrap_or_default();
    entries.into_iter().filter(|entry| entry.is_directory()).map(|entry| entry.name).collect()
}

/// A Global input's content hash; `missing` / `dir` / `error:<code>` when it has no readable content.
async fn hash_file(path: &str) -> String {
    match fs::read_file(path).await {
        Ok(data) => sha256_hex(data),
        Err(error) => match error.code() {
            Some("ENOENT" | "ENOTDIR") => "missing".to_owned(),
            Some("EISDIR") => "dir".to_owned(),
            code => format!("error:{}", code.unwrap_or("unknown")),
        },
    }
}

/// The message with every MCP env/header value of the resolved profile masked, bounded in length.
fn redact(message: &str, resolved: Option<&ResolvedAgentProfile>) -> String {
    let mut text = message.to_owned();
    let servers = resolved.map(|resolved| resolved.mcp_servers.as_slice()).unwrap_or_default();
    let mut secrets: Vec<&String> =
        servers.iter().flat_map(|server| server.env.values().chain(server.headers.values())).filter(|value| str16::len(value) >= 4).collect();
    secrets.sort_by_key(|secret| std::cmp::Reverse(str16::len(secret)));
    for secret in secrets {
        text = text.replace(secret.as_str(), "•••");
    }
    let text = json::non_empty(Some(str16::trim(&text))).unwrap_or("Preparation failed.");
    if str16::len(text) > MAX_REASON_LENGTH {
        format!("{}…", str16::slice(text, 0, MAX_REASON_LENGTH as i64 - 1))
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
#[path = "lifecycle_test.rs"]
pub(super) mod lifecycle_test;
