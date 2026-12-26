//! Port of apps/daemon/src/workflows/triggers/git-poller.ts
//!
//! Automated workflows: the git trigger poller (spec §6.2).
//!
//! ONE poller per repo key (`repo_key_of(url)` + account), shared by every trigger watching that repo. A poller runs up to three channels,
//! each only while a trigger needs it:
//!
//!   refs      `git ls-remote` (push + tag triggers) every 60 s ± 10 %. The default branch (`--symref` reads the WHOLE advertisement) is asked
//!             for only when a `branches: []` push trigger needs it: while unknown, then every 10th poll.
//!   pulls     REST pull requests every 120 s (Bitbucket Cloud 180 s) ± 10 %, with an ETag.
//!   releases  REST releases (GitHub) on the same cadence, with an ETag.
//!
//! Per trigger a cursor (`GitTriggerCursor`, keyed `<workflowId>:<nodeId>`) carries the repo key and event fingerprint it was built for (a
//! change re-baselines), the `seen` state, the fired dedup ring, `last_poll_at`, `last_error` and `failures`. A trigger's first successful poll
//! only baselines. Every poll commits the cursor (seen + fired keys) BEFORE it fires, so a crash can lose a run but never repeat one; a
//! restarted poller over the same state never re-fires.
//!
//! A failed poll fires nothing: the channel backs off exponentially (to 15 min, or longer when the provider said `retry_after_ms`), and every
//! affected cursor shows `last_error` + `failures`.
use super::repo_resolve::ResolveRepo;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_config_3::config_pkg::{GitTriggerEvent, WorkflowStateFile};
use orq_mcp_7::workflows::triggers::git_events::RepoInfo;
use orq_providers_1::providers::types::{ConditionalListOptions, ConditionalPage, PullRequestInfo, ReleaseInfo};
use orq_root_3::workflows::git_remote::LsRemoteResult;
use orq_root_6::accounts::{AccountsService, LsRemoteOptions};
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer, TriggerHost, WorkflowLogger};
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use rt::events::Subscription;
use rt::{Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const REFS_POLL_MS: i64 = 60_000;
const REST_POLL_MS: i64 = 120_000;
const BITBUCKET_CLOUD_REST_POLL_MS: i64 = 180_000;
const POLL_JITTER: f64 = 0.1;
const MAX_BACKOFF_MS: i64 = 15 * 60_000;
/// The default branch is re-read every Nth refs poll.
const DEFAULT_BRANCH_EVERY: i64 = 10;
/// First polls after a (re)arm are spread over this window.
const INITIAL_SPREAD_MS: i64 = 10_000;
/// …except a Bitbucket (Cloud or DC) repo's REST listings, spread wider: Bitbucket's REST quota is small (~1,000 req/h on Cloud, an admin-set
/// bucket on DC), and a daemon start re-arms every trigger at once, so a 10 s sweep over many repos is the burst that drew the first 429s.
const BITBUCKET_REST_INITIAL_SPREAD_MS: i64 = 60_000;
/// Definitions are re-resolved this often too (a project's `origin` can change without an edit).
const RESOLVE_INTERVAL_MS: i64 = 5 * 60_000;

/// What a poller reads a repository with; an `account_id` of `None` reads it as a public one. [`AccountsService`] is one.
#[async_trait(?Send)]
pub trait GitRemoteReader {
    async fn ls_remote(&self, account_id: Option<&str>, url: &str, opts: LsRemoteOptions) -> Result<LsRemoteResult>;
    async fn list_pull_requests(
        &self,
        account_id: Option<&str>,
        url: &str,
        opts: &ConditionalListOptions,
    ) -> Result<ConditionalPage<PullRequestInfo>>;
    async fn list_releases(&self, account_id: Option<&str>, url: &str, opts: &ConditionalListOptions) -> Result<ConditionalPage<ReleaseInfo>>;
}
#[async_trait(?Send)]
impl GitRemoteReader for AccountsService {
    async fn ls_remote(&self, account_id: Option<&str>, url: &str, opts: LsRemoteOptions) -> Result<LsRemoteResult> {
        AccountsService::ls_remote(self, account_id, url, opts).await
    }
    async fn list_pull_requests(
        &self,
        account_id: Option<&str>,
        url: &str,
        opts: &ConditionalListOptions,
    ) -> Result<ConditionalPage<PullRequestInfo>> {
        AccountsService::list_pull_requests(self, account_id, url, opts).await
    }
    async fn list_releases(&self, account_id: Option<&str>, url: &str, opts: &ConditionalListOptions) -> Result<ConditionalPage<ReleaseInfo>> {
        AccountsService::list_releases(self, account_id, url, opts).await
    }
}

/// A change of [`GitPollerState`].
pub type StateMutator = Box<dyn FnOnce(&mut WorkflowStateFile) -> Result<()>>;

/// What the poller needs of the [`WorkflowStateStore`]. A trait because a test wraps `update` to see what each one commits.
pub trait GitPollerState {
    /// See [`WorkflowStateStore::get`].
    fn get(&self) -> WorkflowStateFile;
    /// See [`WorkflowStateStore::update`]: applied before this returns.
    fn update(&self, mutator: StateMutator) -> Promise<Result<()>>;
}
impl GitPollerState for WorkflowStateStore {
    fn get(&self) -> WorkflowStateFile {
        WorkflowStateStore::get(self)
    }
    fn update(&self, mutator: StateMutator) -> Promise<Result<()>> {
        WorkflowStateStore::update(self, mutator)
    }
}

/// What [`create_git_poller`] takes.
#[derive(Clone)]
pub struct GitPollerDeps {
    pub host: Rc<dyn TriggerHost>,
    /// An `Rc<WorkflowStateStore>`.
    pub state: Rc<dyn GitPollerState>,
    pub remote: Rc<dyn GitRemoteReader>,
    pub resolve_repo: ResolveRepo,
    pub clock: Rc<dyn Clock>,
    pub logger: Rc<dyn WorkflowLogger>,
}

/// A git trigger, for the rail.
#[derive(Clone, Debug, PartialEq)]
pub struct GitTriggerState {
    pub repo: Option<RepoInfo>,
    pub baselined: bool,
    pub last_poll_at: Option<String>,
    pub last_error: Option<String>,
    pub failures: i64,
}

rt::string_enum! {
    enum ChannelName { Refs = "refs", Pulls = "pulls", Releases = "releases" }
}
const CHANNELS: [ChannelName; 3] = [ChannelName::Refs, ChannelName::Pulls, ChannelName::Releases];

struct TriggerEntry {
    key: String,
    workflow_id: String,
    node_id: String,
    event: GitTriggerEvent,
    event_key: String,
    poller_key: String,
    channel: ChannelName,
}

#[derive(Default)]
struct ChannelState {
    timer: RefCell<Option<ClockTimer>>,
    running: Cell<bool>,
    again: Cell<bool>,
    failures: Cell<i64>,
    polls: Cell<i64>,
}

struct RepoPoller {
    key: String,
    url: String,
    account_id: Option<String>,
    repo: RepoInfo,
    rest_interval_ms: i64,
    /// The window this repo's first REST polls after a (re)arm are spread over.
    rest_spread_ms: i64,
    triggers: RefCell<IndexMap<String, Rc<TriggerEntry>>>,
    refs: ChannelState,
    pulls: ChannelState,
    releases: ChannelState,
    default_branch: RefCell<Option<String>>,
    removed: Cell<bool>,
}

/// The git trigger poller. Shared as `Rc<GitPoller>`.
pub struct GitPoller {
    deps: GitPollerDeps,
    pollers: RefCell<IndexMap<String, Rc<RepoPoller>>>,
    /// Trigger key → why its repository could not be resolved.
    unresolved: RefCell<IndexMap<String, String>>,
    /// Trigger key → the repo it watches (for `trigger_state`).
    repo_of_trigger: RefCell<IndexMap<String, RepoInfo>>,
    /// Read-only view of the state, set at the start and in every update made here.
    view: RefCell<Rc<WorkflowStateFile>>,
    chain: RefCell<Promise<()>>,
    inflight: RefCell<Vec<Promise<()>>>,
    resolve_timer: RefCell<Option<ClockTimer>>,
    unsubscribe: RefCell<Option<Subscription>>,
    started: Cell<bool>,
    stopped: Cell<bool>,
}

/// A stopped poller over these deps.
pub fn create_git_poller(deps: GitPollerDeps) -> Rc<GitPoller> {
    let view = Rc::new(deps.state.get());
    Rc::new(GitPoller {
        deps,
        pollers: RefCell::default(),
        unresolved: RefCell::default(),
        repo_of_trigger: RefCell::default(),
        view: RefCell::new(view),
        chain: RefCell::new(Promise::resolved(())),
        inflight: RefCell::default(),
        resolve_timer: RefCell::default(),
        unsubscribe: RefCell::default(),
        started: Cell::new(false),
        stopped: Cell::new(false),
    })
}

impl GitPoller {
    /// Reads the definitions and arms the first polls. Under way when this returns; never fails (it logs).
    pub fn start(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }

    /// Cancels every timer; polls in flight finish without committing or firing.
    pub fn stop(&self) {
        todo!()
    }

    /// Re-reads the definitions: adds/removes repos, re-baselines changed triggers. Under way when this returns; never fails (it logs).
    pub fn rearm(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }

    /// For rail summaries; `None` when the trigger has neither a cursor nor a problem (disabled, unknown).
    pub fn trigger_state(&self, workflow_id: &str, node_id: &str) -> Option<GitTriggerState> {
        todo!()
    }

    /// Resolves once no rearm or poll is in flight (tests).
    pub async fn idle(&self) {
        todo!()
    }
}

thread_local!(static RANDOM: RefCell<Option<Rc<dyn Fn() -> f64>>> = const { RefCell::new(None) });

/// `Math.random()`, for the jitter and the spread of the polls.
fn random() -> f64 {
    match RANDOM.with_borrow(Clone::clone) {
        Some(mocked) => mocked(),
        None => rt::num::random(),
    }
}

/// The pollers' randomness is mocked until this is dropped ([`mock_poll_random`]).
#[must_use]
pub struct PollRandomGuard(());
impl Drop for PollRandomGuard {
    fn drop(&mut self) {
        let mocked = RANDOM.take();
        drop(mocked);
    }
}

/// A test's `mock.method(Math, "random", f)`: the pollers of this thread draw from `f` until the guard is dropped.
pub fn mock_poll_random(f: impl Fn() -> f64 + 'static) -> PollRandomGuard {
    let _old = RANDOM.replace(Some(Rc::new(f)));
    PollRandomGuard(())
}
