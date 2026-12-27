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
use super::repo_resolve::{ResolveRepo, ResolvedRepo};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{GitTriggerPullRequest, WorkflowNodeType, WorkflowRunSkipReason, WorkflowTriggerKind, WorkflowTriggerPayload};
use orq_config_3::config_pkg::{GitRepoRef, GitTriggerCursor, GitTriggerEvent, TriggerGitConfig, WorkflowEtag, WorkflowStateFile};
use orq_mcp_7::workflows::triggers::git_events::{
    DetectedEvent, Detection, MAX_FIRES_PER_POLL, RepoInfo, detect_pull_requests, detect_push, detect_releases, detect_tags, event_key_of,
    push_fired, same_sha,
};
use orq_providers_1::providers::types::{ConditionalListOptions, ConditionalPage, MAX_RETRY_AFTER_MS, PullRequestInfo, ReleaseInfo};
use orq_root_3::workflows::git_remote::{
    LsRemoteResult, is_full_sha, parse_remote_url, redact_url_userinfo, repo_display_name, repo_key_of, strip_url_credentials,
};
use orq_root_6::accounts::{AccountsService, LsRemoteOptions};
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer, EnabledTrigger, FireRequest, TriggerHost, WorkflowLogger};
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use rt::events::Subscription;
use rt::json::Value;
use rt::{Error, Promise, Result, num, sort, str16};
use serde_json::json;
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
    async fn list_releases(
        &self,
        account_id: Option<&str>,
        url: &str,
        opts: &ConditionalListOptions,
    ) -> Result<ConditionalPage<ReleaseInfo>>;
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
    async fn list_releases(
        &self,
        account_id: Option<&str>,
        url: &str,
        opts: &ConditionalListOptions,
    ) -> Result<ConditionalPage<ReleaseInfo>> {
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
impl RepoPoller {
    fn channel(&self, channel: ChannelName) -> &ChannelState {
        match channel {
            ChannelName::Refs => &self.refs,
            ChannelName::Pulls => &self.pulls,
            ChannelName::Releases => &self.releases,
        }
    }
    fn interval_of(&self, channel: ChannelName) -> i64 {
        if channel == ChannelName::Refs { REFS_POLL_MS } else { self.rest_interval_ms }
    }
    fn users_of(&self, channel: ChannelName) -> Vec<Rc<TriggerEntry>> {
        self.triggers.borrow().values().filter(|entry| entry.channel == channel).cloned().collect()
    }
}

/// The triggers that watch one repo with one account.
struct Group {
    url: String,
    account_id: Option<String>,
    entries: Vec<Rc<TriggerEntry>>,
}

/// An event to fire (or to record as skipped), and whose it is.
struct Fire {
    entry: Rc<TriggerEntry>,
    event: DetectedEvent,
}
impl Fire {
    fn request(&self, text: String) -> FireRequest {
        FireRequest {
            workflow_id: self.entry.workflow_id.clone(),
            trigger_node_id: Some(self.entry.node_id.clone()),
            kind: WorkflowTriggerKind::Git,
            payload: WorkflowTriggerPayload::Git(Box::new(self.event.payload.clone())),
            text: Some(text),
        }
    }
}

/// Judges a poll's answer for one trigger; `None` = nothing decidable this poll, or a 304: only `last_poll_at` moves.
type Detect = Box<dyn Fn(&TriggerEntry, &GitTriggerCursor) -> Option<Detection>>;

fn git_cursor_key(workflow_id: &str, node_id: &str) -> String {
    format!("{workflow_id}:{node_id}")
}

fn channel_of(event: &GitTriggerEvent) -> ChannelName {
    match event {
        GitTriggerEvent::Push { .. } | GitTriggerEvent::Tag { .. } | GitTriggerEvent::Other(_) => ChannelName::Refs,
        GitTriggerEvent::PullRequest { .. } => ChannelName::Pulls,
        GitTriggerEvent::Release { .. } => ChannelName::Releases,
    }
}

fn etag_key(channel: ChannelName, poller_key: &str) -> String {
    format!("git:{channel}:{poller_key}")
}

/// The poller key an [`etag_key`] is of; `None` for any other key.
fn poller_of_etag(key: &str) -> Option<&str> {
    rt::re!(r"^git:(pulls|releases):(.*)$").exec(key)?.get(2)
}

/// A short, credential-free reason for a trigger card: "auth rejected", "missing scope read:pullrequest", …
fn describe_poll_error(error: &Error) -> String {
    match error.prop("kind").and_then(Value::as_str) {
        Some("auth") => "auth rejected".into(),
        Some("missing_scope") => match rt::re!(r"read:[a-z_]+", "i").exec(error.message()) {
            Some(scope) => format!("missing scope {}", scope.text()),
            None => "missing scope".into(),
        },
        Some("rate_limited") => "rate limited".into(),
        Some("not_found") => "repository not found".into(),
        Some("timeout") => "timed out".into(),
        _ => {
            let flat = rt::re!(r"\s+", "g").replace(&redact_url_userinfo(error.message()), " ");
            let flat = str16::trim(&flat);
            if str16::len(flat) > 300 {
                format!("{}…", str16::slice(flat, 0, 299))
            } else if flat.is_empty() {
                "poll failed".into()
            } else {
                flat.to_owned()
            }
        }
    }
}

/// The cursor was built for another repo or filter than the trigger's.
fn is_stale(cursor: &GitTriggerCursor, entry: &TriggerEntry) -> bool {
    cursor.repo_key != entry.poller_key || cursor.event_key != entry.event_key
}

fn fresh_cursor(entry: &TriggerEntry, previous: Option<&GitTriggerCursor>) -> GitTriggerCursor {
    GitTriggerCursor {
        repo_key: entry.poller_key.clone(),
        event_key: entry.event_key.clone(),
        // Dedup keys outlive a re-baseline: a key already fired is never fired again.
        fired: previous.map(|previous| previous.fired.clone()).unwrap_or_default(),
        ..Default::default()
    }
}

fn jitter(ms: f64) -> f64 {
    num::round(ms * (1.0 + (random() * 2.0 - 1.0) * POLL_JITTER))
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
        if self.started.replace(true) {
            return self.chain.borrow().clone();
        }
        self.stopped.set(false);
        self.view.replace(Rc::new(self.deps.state.get()));
        let this = self.clone();
        let subscription = self.deps.host.on_definitions_changed(Rc::new(move || this.rearm().detach()));
        self.unsubscribe.replace(Some(subscription));
        self.rearm()
    }

    /// Cancels every timer; polls in flight finish without committing or firing.
    pub fn stop(&self) {
        self.stopped.set(true);
        let subscription = self.unsubscribe.take();
        if let Some(subscription) = subscription {
            subscription.off();
        }
        cancel(&self.resolve_timer);
        let pollers: Vec<_> = self.pollers.borrow().values().cloned().collect();
        for poller in pollers {
            for channel in CHANNELS {
                cancel(&poller.channel(channel).timer);
            }
        }
    }

    /// Re-reads the definitions: adds/removes repos, re-baselines changed triggers. Under way when this returns; never fails (it logs).
    pub fn rearm(self: &Rc<Self>) -> Promise<()> {
        let (previous, this) = (self.chain.borrow().clone(), self.clone());
        // TS logs "workflow git trigger: rearm failed" when this throws; nothing in it can fail here.
        let next = rt::spawn(async move {
            previous.await;
            // Never within the caller's turn.
            rt::promise::tick().await;
            if this.stopped.get() || !this.started.get() {
                return;
            }
            this.reconcile().await;
            this.arm_resolve_timer();
        });
        self.chain.replace(next.clone());
        next
    }

    /// For rail summaries; `None` when the trigger has neither a cursor nor a problem (disabled, unknown).
    pub fn trigger_state(&self, workflow_id: &str, node_id: &str) -> Option<GitTriggerState> {
        let key = git_cursor_key(workflow_id, node_id);
        let view = self.view();
        let cursor = view.git.get(&key);
        let problem = self.unresolved.borrow().get(&key).cloned();
        if cursor.is_none() && problem.is_none() {
            return None;
        }
        Some(GitTriggerState {
            repo: self.repo_of_trigger.borrow().get(&key).cloned(),
            baselined: cursor.is_some_and(|cursor| cursor.baselined),
            last_poll_at: cursor.and_then(|cursor| cursor.last_poll_at.clone()),
            last_error: problem.or_else(|| cursor?.last_error.clone()),
            failures: cursor.map_or(0, |cursor| cursor.failures),
        })
    }

    /// Resolves once no rearm or poll is in flight (tests).
    pub async fn idle(&self) {
        loop {
            let seen_chain = self.chain.borrow().clone();
            let pending = self.inflight.borrow().clone();
            seen_chain.clone().await;
            for poll in pending {
                poll.await;
            }
            if seen_chain.ptr_eq(&self.chain.borrow()) && self.inflight.borrow().is_empty() {
                return;
            }
            // A settled poll may not have left `inflight` yet.
            rt::promise::tick().await;
        }
    }

    fn view(&self) -> Rc<WorkflowStateFile> {
        self.view.borrow().clone()
    }

    fn track(self: &Rc<Self>, poll: Promise<()>) {
        self.inflight.borrow_mut().push(poll.clone());
        let this = self.clone();
        let forget = async move {
            poll.clone().await;
            this.inflight.borrow_mut().retain(|other| !other.ptr_eq(&poll));
        };
        rt::spawn(forget).detach();
    }

    /// Applied, and visible in `view`, before this returns.
    fn update(self: &Rc<Self>, mutator: impl FnOnce(&mut WorkflowStateFile) + 'static) -> Promise<Result<()>> {
        let this = self.clone();
        self.deps.state.update(Box::new(move |draft| {
            mutator(draft);
            this.view.replace(Rc::new(draft.clone()));
            Ok(())
        }))
    }

    /// One of these users still has to make its baseline.
    fn needs_baseline(&self, users: &[Rc<TriggerEntry>]) -> bool {
        let view = self.view();
        users.iter().any(|entry| view.git.get(&entry.key).is_none_or(|cursor| !cursor.baselined))
    }

    // Definitions → pollers

    async fn reconcile(self: &Rc<Self>) {
        let enabled = self.deps.host.enabled_triggers(WorkflowNodeType::TriggerGit);
        let git = |enabled: EnabledTrigger| {
            let config = enabled.node.config_of::<TriggerGitConfig>()?.clone();
            Some((enabled, config))
        };
        let live: Vec<_> = enabled.into_iter().filter(|enabled| enabled.node.disabled != Some(true)).filter_map(git).collect();
        let resolving = live.iter().map(|(EnabledTrigger { workflow, node }, config)| {
            let (workflow, node_id, repo) = (workflow.clone(), node.id.clone(), config.repo.clone());
            let (resolve_repo, logger) = (self.deps.resolve_repo.clone(), self.deps.logger.clone());
            async move {
                resolve_repo(workflow.clone(), repo).await.unwrap_or_else(|error| {
                    let meta = json!({ "workflowId": workflow.id, "nodeId": node_id, "error": error.message() });
                    logger.debug("workflow git trigger: repository resolution failed", meta);
                    None
                })
            }
        });
        let resolved: Vec<Option<ResolvedRepo>> = rt::promise::all_settled(resolving).await;
        if self.stopped.get() {
            return;
        }

        let mut live_keys: IndexSet<String> = IndexSet::new();
        let mut entries: Vec<Rc<TriggerEntry>> = Vec::new();
        let mut wanted: IndexMap<String, Group> = IndexMap::new();
        let mut unresolved = IndexMap::new();
        let mut repo_of_trigger = IndexMap::new();
        for ((EnabledTrigger { workflow, node }, TriggerGitConfig { repo, event, .. }), target) in live.into_iter().zip(resolved) {
            let key = git_cursor_key(&workflow.id, &node.id);
            live_keys.insert(key.clone());
            let Some(target) = target else {
                let problem = match repo {
                    GitRepoRef::Project { .. } => "The project has no git remote to watch",
                    GitRepoRef::Url { .. } | GitRepoRef::Other(_) => "The repository could not be resolved",
                };
                unresolved.insert(key, problem.to_owned());
                continue;
            };
            let url = strip_url_credentials(str16::trim(&target.url));
            let Some(repo_key) = repo_key_of(&url) else {
                unresolved.insert(key, "Unsupported repository URL".to_owned());
                continue;
            };
            let poller_key = format!("{repo_key}|{}", target.account_id.as_deref().unwrap_or("anonymous"));
            let entry = Rc::new(TriggerEntry {
                key: key.clone(),
                workflow_id: workflow.id.clone(),
                node_id: node.id.clone(),
                event_key: event_key_of(&event),
                channel: channel_of(&event),
                event,
                poller_key: poller_key.clone(),
            });
            entries.push(entry.clone());
            repo_of_trigger.insert(key, RepoInfo { name: repo_display_name(&url), url: url.clone(), ..Default::default() });
            let group = wanted.entry(poller_key).or_insert_with(|| Group { url, account_id: target.account_id, entries: Vec::new() });
            group.entries.push(entry);
        }
        self.unresolved.replace(unresolved);
        self.repo_of_trigger.replace(repo_of_trigger);

        // Cursors: fresh for new / re-pointed / re-filtered triggers; pruned for gone ones (an unresolved trigger keeps its cursor: a
        // transient failure must not cost its baseline).
        let wanted_keys: IndexSet<String> = wanted.keys().cloned().collect();
        let unwanted_etag = move |key: &str| poller_of_etag(key).is_some_and(|poller| !wanted_keys.contains(poller));
        let view = self.view();
        let needs_write = entries.iter().any(|entry| view.git.get(&entry.key).is_none_or(|cursor| is_stale(cursor, entry)))
            || view.git.keys().any(|key| !live_keys.contains(key))
            || view.etags.keys().any(|key| unwanted_etag(key));
        if needs_write {
            let written = self.update(move |draft| {
                for entry in &entries {
                    let cursor = draft.git.get(&entry.key);
                    if cursor.is_none_or(|cursor| is_stale(cursor, entry)) {
                        let fresh = fresh_cursor(entry, cursor);
                        draft.git.insert(entry.key.clone(), fresh);
                    }
                }
                draft.git.retain(|key, _| live_keys.contains(key));
                draft.etags.retain(|key, _| !unwanted_etag(key));
            });
            let _ = written.await;
        }
        if self.stopped.get() {
            return;
        }

        let pollers: Vec<_> = self.pollers.borrow().values().cloned().collect();
        for poller in pollers {
            if wanted.contains_key(&poller.key) {
                continue;
            }
            poller.removed.set(true);
            for channel in CHANNELS {
                cancel(&poller.channel(channel).timer);
            }
            self.pollers.borrow_mut().shift_remove(&poller.key);
        }
        for (key, group) in wanted {
            let known = self.pollers.borrow().get(&key).cloned();
            let poller = known.unwrap_or_else(|| self.add_poller(key, &group));
            poller.triggers.replace(group.entries.into_iter().map(|entry| (entry.key.clone(), entry)).collect());
            for channel in CHANNELS {
                let ch = poller.channel(channel);
                let users = poller.users_of(channel);
                if users.is_empty() {
                    cancel(&ch.timer);
                    continue;
                }
                let needs_baseline = self.needs_baseline(&users);
                if ch.running.get() {
                    if needs_baseline && ch.failures.get() == 0 {
                        ch.again.set(true);
                    }
                } else if ch.timer.borrow().is_none() || (needs_baseline && ch.failures.get() == 0) {
                    let spread = if channel == ChannelName::Refs { INITIAL_SPREAD_MS } else { poller.rest_spread_ms };
                    self.schedule(&poller, channel, num::round(random() * spread as f64));
                }
            }
        }
    }

    fn add_poller(&self, key: String, group: &Group) -> Rc<RepoPoller> {
        let remote = parse_remote_url(&group.url);
        let remote_host = remote.as_ref().map(|remote| remote.host.as_str());
        let poller = Rc::new(RepoPoller {
            key: key.clone(),
            url: group.url.clone(),
            account_id: group.account_id.clone(),
            repo: RepoInfo { url: group.url.clone(), name: repo_display_name(&group.url), ..Default::default() },
            rest_interval_ms: if remote_host == Some("bitbucket.org") { BITBUCKET_CLOUD_REST_POLL_MS } else { REST_POLL_MS },
            // GitHub's quota takes the plain sweep; every other forge here is Bitbucket (Cloud or DC).
            rest_spread_ms: if remote_host == Some("github.com") { INITIAL_SPREAD_MS } else { BITBUCKET_REST_INITIAL_SPREAD_MS },
            triggers: RefCell::default(),
            refs: ChannelState::default(),
            pulls: ChannelState::default(),
            releases: ChannelState::default(),
            default_branch: RefCell::default(),
            removed: Cell::new(false),
        });
        self.pollers.borrow_mut().insert(key, poller.clone());
        poller
    }

    // Channels

    fn schedule(self: &Rc<Self>, poller: &Rc<RepoPoller>, channel: ChannelName, delay_ms: f64) {
        let ch = poller.channel(channel);
        cancel(&ch.timer);
        if self.is_over(poller) {
            return;
        }
        let (this, polled) = (self.clone(), poller.clone());
        let on_due = move || {
            polled.channel(channel).timer.take();
            let (runner, polled) = (this.clone(), polled.clone());
            this.track(rt::spawn(async move { runner.run(&polled, channel).await }));
        };
        let timer = self.deps.clock.set_timeout(Box::new(on_due), delay_ms.max(0.0) as i64);
        ch.timer.replace(Some(timer));
    }

    /// Nothing may be committed or fired for this repo any more.
    fn is_over(&self, poller: &RepoPoller) -> bool {
        self.stopped.get() || poller.removed.get()
    }

    async fn run(self: &Rc<Self>, poller: &Rc<RepoPoller>, channel: ChannelName) {
        let ch = poller.channel(channel);
        if self.is_over(poller) {
            return;
        }
        if ch.running.get() {
            ch.again.set(true);
            return;
        }
        ch.running.set(true);
        ch.again.set(false);
        let polled = self.poll(poller, channel).await;
        match &polled {
            Ok(()) => ch.failures.set(0),
            Err(error) => {
                ch.failures.set(ch.failures.get() + 1);
                self.record_failure(poller, channel, error).await;
            }
        }
        ch.running.set(false);
        if self.is_over(poller) || poller.users_of(channel).is_empty() {
            return;
        }
        let interval = poller.interval_of(channel) as f64;
        let delay = match polled {
            Ok(()) if ch.again.get() => 0.0,
            Ok(()) => jitter(interval),
            Err(error) => {
                let hinted = error.prop("retryAfterMs").and_then(Value::as_f64).filter(|hinted| *hinted > 0.0);
                let backoff = (interval * 2f64.powf(ch.failures.get() as f64)).min(MAX_BACKOFF_MS as f64);
                jitter(backoff).max(hinted.map_or(0.0, |hinted| hinted.min(MAX_RETRY_AFTER_MS)))
            }
        };
        self.schedule(poller, channel, delay);
    }

    async fn poll(self: &Rc<Self>, poller: &Rc<RepoPoller>, channel: ChannelName) -> Result<()> {
        let users = poller.users_of(channel);
        if users.is_empty() {
            return Ok(());
        }
        let account_id = poller.account_id.as_deref();
        if channel == ChannelName::Refs {
            return self.poll_refs(poller, users).await;
        }

        let key = etag_key(channel, &poller.key);
        // A trigger that still needs its baseline needs the page itself, not a 304.
        let etag = if self.needs_baseline(&users) { None } else { self.view().etags.get(&key).map(|cached| cached.etag.clone()) };
        let mut opts = ConditionalListOptions { etag, known_open: None };
        let (page_etag, unsupported, detect): (Option<String>, bool, Detect) = if channel == ChannelName::Pulls {
            // The PRs any trigger here last saw open: a provider whose listing can miss one (DC) looks it up.
            let mut known_open: Vec<i64> = self.known_open(&users).into_iter().collect();
            if !known_open.is_empty() {
                sort::sort_by(&mut known_open, |a, b| b.cmp(a));
                opts.known_open = Some(known_open);
            }
            let page = self.deps.remote.list_pull_requests(account_id, &poller.url, &opts).await?;
            let ConditionalPage::Page { etag, items, unsupported } = page else {
                return self.commit_unchanged(poller, users).await;
            };
            let repo = poller.repo.clone();
            let detect = move |entry: &TriggerEntry, cursor: &GitTriggerCursor| {
                let GitTriggerEvent::PullRequest { actions, base_branches, .. } = &entry.event else {
                    return None;
                };
                Some(detect_pull_requests(actions, base_branches.as_deref(), cursor.into(), &items, &repo))
            };
            (etag, unsupported, Box::new(detect))
        } else {
            let page = self.deps.remote.list_releases(account_id, &poller.url, &opts).await?;
            let ConditionalPage::Page { etag, items, unsupported } = page else {
                return self.commit_unchanged(poller, users).await;
            };
            let repo = poller.repo.clone();
            let detect = move |entry: &TriggerEntry, cursor: &GitTriggerCursor| {
                let GitTriggerEvent::Release { include_prereleases, .. } = &entry.event else {
                    return None;
                };
                Some(detect_releases(*include_prereleases, cursor.into(), &items, &repo))
            };
            (etag, unsupported, Box::new(detect))
        };
        if self.is_over(poller) {
            return Ok(());
        }
        if unsupported {
            self.mark_error(users, "Releases are only available on GitHub".to_owned(), false).await;
            return Ok(());
        }
        // The ETag rides the SAME update as the cursors that judged this page: written apart, a stop between the two persisted the new
        // ETag beside the old cursors, and every later 304 hid the changes that page held until the listing changed again.
        let write_etag = move |draft: &mut WorkflowStateFile| {
            match page_etag.filter(|etag| !etag.is_empty()) {
                Some(etag) => draft.etags.insert(key, WorkflowEtag { etag, body: Some(Value::Null) }),
                None => draft.etags.shift_remove(&key),
            };
        };
        self.commit(poller, users, detect, write_etag).await
    }

    async fn poll_refs(self: &Rc<Self>, poller: &Rc<RepoPoller>, users: Vec<Rc<TriggerEntry>>) -> Result<()> {
        let ch = &poller.refs;
        let watches_default = |entry: &Rc<TriggerEntry>| matches!(&entry.event, GitTriggerEvent::Push { branches, .. } if branches.iter().all(|branch| str16::trim(branch).is_empty()));
        let wants_default = users.iter().any(watches_default);
        let ask_default = wants_default && (poller.default_branch.borrow().is_none() || ch.polls.get() % DEFAULT_BRANCH_EVERY == 0);
        let opts = LsRemoteOptions { default_branch: Some(ask_default), ..Default::default() };
        let refs = self.deps.remote.ls_remote(poller.account_id.as_deref(), &poller.url, opts).await?;
        ch.polls.set(ch.polls.get() + 1);
        if ask_default && let Some(default_branch) = refs.default_branch.clone().filter(|branch| !branch.is_empty()) {
            poller.default_branch.replace(Some(default_branch));
        }
        let (repo, default_branch) = (poller.repo.clone(), poller.default_branch.borrow().clone());
        let detect = move |entry: &TriggerEntry, cursor: &GitTriggerCursor| match &entry.event {
            GitTriggerEvent::Push { branches, .. } => detect_push(branches, cursor.into(), &refs, default_branch.as_deref(), &repo),
            GitTriggerEvent::Tag { pattern, .. } => Some(detect_tags(pattern.as_deref(), cursor.into(), &refs, &repo)),
            _ => None,
        };
        self.commit(poller, users, Box::new(detect), |_| ()).await
    }

    /// The PR numbers these triggers' cursors hold as open.
    fn known_open(&self, users: &[Rc<TriggerEntry>]) -> IndexSet<i64> {
        let view = self.view();
        let seen = users.iter().filter_map(|entry| view.git.get(&entry.key)).flat_map(|cursor| &cursor.seen);
        let open = seen.filter(|(_, value)| value.starts_with("open:"));
        open.filter_map(|(key, _)| Some(num::number(rt::re!(r"^pr:(\d+)$").exec(key)?.str(1)) as i64)).collect()
    }

    /// A 304: nothing changed since the page every cursor already judged.
    async fn commit_unchanged(self: &Rc<Self>, poller: &Rc<RepoPoller>, users: Vec<Rc<TriggerEntry>>) -> Result<()> {
        self.commit(poller, users, Box::new(|_, _| None), |_| ()).await
    }

    /// Applies each trigger's detection to its cursor in ONE state update (synchronous against the live state, so an edit's re-baseline
    /// cannot interleave), waits for it to land, then fires.
    async fn commit(
        self: &Rc<Self>,
        poller: &Rc<RepoPoller>,
        users: Vec<Rc<TriggerEntry>>,
        detect: Detect,
        also_write: impl FnOnce(&mut WorkflowStateFile) + 'static,
    ) -> Result<()> {
        if self.is_over(poller) {
            return Ok(());
        }
        let Self { deps, stopped, .. } = &**self;
        let now = deps.clock.now().to_iso_string()?;
        let found: Rc<RefCell<(Vec<Fire>, Vec<Fire>)>> = Rc::default();
        let sorted_out = found.clone();
        let written = self.update(move |draft| {
            let (to_fire, to_skip) = &mut *sorted_out.borrow_mut();
            for entry in users {
                let Some(cursor) = draft.git.get_mut(&entry.key).filter(|cursor| !is_stale(cursor, &entry)) else {
                    continue;
                };
                let detection = detect(&entry, cursor);
                cursor.last_poll_at = Some(now.clone());
                cursor.last_error = None;
                cursor.failures = 0;
                let Some(Detection { seen, events }) = detection else {
                    continue;
                };
                let mut fired: IndexSet<String> = cursor.fired.iter().cloned().collect();
                let fresh: Vec<DetectedEvent> = events.into_iter().filter(|event| !fired.contains(&event.key)).collect();
                let mut new_keys = Vec::new();
                for (index, event) in fresh.into_iter().enumerate() {
                    if !fired.insert(event.key.clone()) {
                        continue;
                    }
                    new_keys.push(event.key.clone());
                    let list = if index < MAX_FIRES_PER_POLL { &mut *to_fire } else { &mut *to_skip };
                    list.push(Fire { entry: entry.clone(), event });
                }
                cursor.baselined = true;
                cursor.seen = seen;
                cursor.fired = push_fired(&cursor.fired, &new_keys);
            }
            also_write(draft);
        });
        if let Err(error) = written.await {
            let meta = json!({ "repo": poller.repo.name, "error": error.message() });
            deps.logger.error("workflow git trigger: could not persist a poll (firing anyway; memory dedups)", meta);
        }
        let (mut to_fire, to_skip) = found.take();
        self.complete_abbreviated_heads(poller, &mut to_fire).await;
        for fire in to_fire {
            if stopped.get() {
                return Ok(());
            }
            if let Err(error) = deps.host.fire(fire.request(fire.event.text.clone())).await {
                let meta = json!({ "trigger": fire.entry.key, "error": error.message() });
                deps.logger.error("workflow git trigger: could not start a run", meta);
            }
        }
        for skip in to_skip {
            if stopped.get() {
                return Ok(());
            }
            let request = skip.request(format!("{} (more than {MAX_FIRES_PER_POLL} events in one poll)", skip.event.text));
            if let Err(error) = deps.host.record_skipped(request, WorkflowRunSkipReason::Missed).await {
                let meta = json!({ "trigger": skip.entry.key, "error": error.message() });
                deps.logger.error("workflow git trigger: could not record a skipped run", meta);
            }
        }
        Ok(())
    }

    /// Bitbucket Cloud lists a PR's head as 12 hex, which a clone cannot fetch by id. Before a PR event fires, its head is completed from the
    /// repo's branch heads (one `ls-remote`, only when needed): a same-repo PR's branch still at that commit names it in full. Best effort: a
    /// fork's PR, a branch that moved on or a failed read keeps the abbreviation (the clone resolves or refuses it). The dedup key is left as
    /// detected.
    async fn complete_abbreviated_heads(&self, poller: &RepoPoller, fires: &mut [Fire]) {
        let is_short =
            |event: &DetectedEvent| event.payload.pr.is_some() && !event.payload.sha.is_empty() && !is_full_sha(&event.payload.sha);
        let short: Vec<&mut DetectedEvent> = fires.iter_mut().map(|fire| &mut fire.event).filter(|event| is_short(event)).collect();
        if short.is_empty() || self.is_over(poller) {
            return;
        }
        let opts = LsRemoteOptions { default_branch: Some(false), ..Default::default() };
        let heads = match self.deps.remote.ls_remote(poller.account_id.as_deref(), &poller.url, opts).await {
            Ok(refs) => refs.heads,
            Err(error) => {
                let meta = json!({ "repo": poller.repo.name, "error": describe_poll_error(&error) });
                self.deps.logger.debug("workflow git trigger: could not complete an abbreviated PR head", meta);
                return;
            }
        };
        for DetectedEvent { payload, .. } in short {
            let Some(pr) = &mut payload.pr else { continue };
            let GitTriggerPullRequest { head, head_sha, .. } = pr;
            let Some(full) = heads.get(head).filter(|full| is_full_sha(full) && same_sha(full, &payload.sha)) else {
                continue;
            };
            head_sha.clone_from(full);
            payload.sha.clone_from(full);
        }
    }

    async fn mark_error(self: &Rc<Self>, users: Vec<Rc<TriggerEntry>>, message: String, count_failure: bool) {
        let written = self.update(move |draft| {
            for entry in users {
                let Some(cursor) = draft.git.get_mut(&entry.key).filter(|cursor| !is_stale(cursor, &entry)) else {
                    continue;
                };
                cursor.last_error = Some(message.clone());
                cursor.failures += i64::from(count_failure);
            }
        });
        let _ = written.await;
    }

    async fn record_failure(self: &Rc<Self>, poller: &RepoPoller, channel: ChannelName, error: &Error) {
        let message = describe_poll_error(error);
        let meta = json!({ "repo": poller.repo.name, "channel": channel, "error": message });
        self.deps.logger.warn("workflow git trigger: poll failed", meta);
        if self.is_over(poller) {
            return;
        }
        self.mark_error(poller.users_of(channel), message, true).await;
    }

    fn arm_resolve_timer(self: &Rc<Self>) {
        cancel(&self.resolve_timer);
        if self.stopped.get() {
            return;
        }
        let this = self.clone();
        let on_due = move || {
            this.resolve_timer.take();
            this.rearm().detach();
        };
        let timer = self.deps.clock.set_timeout(Box::new(on_due), RESOLVE_INTERVAL_MS);
        self.resolve_timer.replace(Some(timer));
    }
}

/// `timer?.cancel(); timer = null`.
fn cancel(timer: &RefCell<Option<ClockTimer>>) {
    let armed = timer.take();
    if let Some(armed) = armed {
        armed.cancel();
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

#[cfg(test)]
#[path = "git_poller_test.rs"]
mod git_poller_test;
