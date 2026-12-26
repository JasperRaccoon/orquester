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
use super::preparer::{SessionProfilePrepareLogger, SessionProfilePreparers};
use super::service::{SessionProfilePrepareStatusSource, SessionProfileServiceEvents};
use async_trait::async_trait;
use indexmap::IndexSet;
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_api_5::api_pkg::{
    SESSION_PROFILES_CHANNEL, SessionProfileAgentId, SessionProfileEventType, SessionProfilePrepareStatus, SessionProfilePrepareStatusResponse,
};
use orq_root_3::broadcaster::EventPublisher;
use orq_root_3::session_profiles::resolve::SessionProfileSource;
use orq_session_profiles_1::session_profiles::store::{SessionProfileReader, SessionProfileStore};
use rt::Promise;
use rt::date::Date;
use rt::events::{Emitter, Subscription};
use std::rc::{Rc, Weak};

pub const SESSION_PROFILE_PREPARE_CONCURRENCY: usize = 2;
/// How long a dir handed out by `ensure_ready` is protected from GC without a lease (launch in progress).
pub const SESSION_PROFILE_HANDOUT_GRACE_MS: i64 = 10 * 60_000;
/// The slow periodic GC pass after `start()`: collects what no trigger would, the leased versions of a deleted profile (no publish ever runs for
/// it again) once their sessions end.
pub const SESSION_PROFILE_GC_INTERVAL_MS: i64 = 60 * 60_000;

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

/// Built with [`SessionProfileLifecycleOptions::new`], then the optional fields by struct update.
#[derive(Clone)]
pub struct SessionProfileLifecycleOptions {
    pub appdir: String,
    pub store: Rc<dyn SessionProfileSourceReader>,
    /// The daemon user's own agent homes (`resolve_agent_homes`).
    pub system_homes: AgentHomes,
    /// A managed account's home; `None` when the account does not exist (or is another agent's).
    pub account_home: Rc<dyn Fn(SessionProfileAgentId, &str) -> Option<String>>,
    /// The agent family's default account (`None` = System); the account a new profile is prepared for.
    pub default_account_id: Option<AgentLookup>,
    /// The installed CLI's version (registry), part of the fingerprint.
    pub cli_version: Option<AgentLookup>,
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
        account_home: Rc<dyn Fn(SessionProfileAgentId, &str) -> Option<String>>,
    ) -> Self {
        Self {
            appdir: appdir.into(),
            store,
            system_homes,
            account_home,
            default_account_id: None,
            cli_version: None,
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

/// The preparation lifecycle, shared as the `Rc` [`new`](Self::new) answers. Its jobs are spawned with their own `Rc`, so a preparation finishes
/// even when the caller drops the future that asked for it.
pub struct SessionProfileLifecycle {
    pub events: SessionProfileLifecycleEvents,
    options: SessionProfileLifecycleOptions,
    this: Weak<Self>,
}
impl SessionProfileLifecycle {
    /// `new SessionProfileLifecycle(options)`. Does no I/O.
    pub fn new(options: SessionProfileLifecycleOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { events: SessionProfileLifecycleEvents::default(), options, this: this.clone() })
    }

    // API

    /// The prepared dir of the profile's CURRENT revision for this agent (and account, for a `per_account` agent; `account_id` `None`/""/"system" =
    /// System). Waits for a preparation in flight; prepares now when missing or stale. Fails with a `SessionProfileError`:
    /// `PROFILE_UNSUPPORTED_AGENT` (no preparer), `PROFILE_NOT_FOUND` (deleted profile: the launch falls back to Global with a notice, spec §5.6),
    /// `PROFILE_NOT_READY` (preparation failed, the account is gone, or the daemon is stopping; the message is the reason). Never a Global
    /// fallback.
    pub async fn ensure_ready(&self, profile_id: &str, agent: SessionProfileAgentId, account_id: Option<&str>) -> rt::Result<SessionProfileReady> {
        todo!()
    }

    /// Each agent's preparation state of the profile (see the module header for the aggregation).
    pub fn status(&self, profile_id: &str) -> Vec<SessionProfilePrepareStatus> {
        todo!()
    }

    /// For `SessionProfileServiceOptions::prepare_status`. The answer keeps the lifecycle alive.
    pub fn prepare_status_source(&self) -> SessionProfilePrepareStatusSource {
        todo!()
    }

    /// Forces a fresh preparation of one key (e.g. Codex's launcher found the prepared home's state DB missing, spec §6.2) in the background; the
    /// next `ensure_ready` waits for it.
    pub fn mark_stale(&self, profile_id: &str, agent: SessionProfileAgentId, account_id: Option<&str>) {
        todo!()
    }

    /// The agent's Global config files changed: re-check its keys (only those whose inputs moved re-prepare).
    pub fn global_config_changed(&self, agent: SessionProfileAgentId) {
        todo!()
    }

    /// Subscribes to the profile service's `changed` / `deleted`, until the answer's `off()` or `stop()`.
    pub fn attach(&self, events: &SessionProfileServiceEvents) -> Subscription {
        todo!()
    }

    /// Daemon boot: empties the staging root (leftovers of an interrupted preparation), registers the current versions on disk (dropping the
    /// pointers of deleted profiles), checks every profile's keys and seeds its default ones in the background (stale or missing: re-prepared),
    /// then collects garbage in the background (a legacy unversioned key dir counts as stale).
    pub async fn start(&self) -> rt::Result<()> {
        todo!()
    }

    /// One GC pass over every key on disk, started now whether or not the answer is awaited: removes each non-current version (and legacy key-dir
    /// content) that no live session leases, then empty dirs. See the module header for the rule. Failures are only logged.
    pub fn gc(&self) -> Promise<()> {
        todo!()
    }

    /// Stops scheduling, aborts preparations in flight (`ctx.signal`) and detaches from the service.
    pub fn stop(&self) {
        todo!()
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

/// The key's current version name, or `None` (no pointer, unreadable, or not a version name).
pub async fn read_current_version(key_dir: &str) -> Option<String> {
    todo!()
}
