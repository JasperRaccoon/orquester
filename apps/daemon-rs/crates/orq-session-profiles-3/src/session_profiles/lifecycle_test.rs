//! Port of apps/daemon/src/session-profiles/lifecycle.test.ts
use super::*;
use crate::session_profiles::manifest::claude::ClaudePreparedSection;
use crate::session_profiles::manifest::codex::CodexPreparedSection;
use crate::session_profiles::manifest::{ExpectedPreparedManifest, PreparedSections, read_prepared_manifest};
use crate::session_profiles::service::{SessionProfileService, SessionProfileServiceOptions};
use orq_api_5::api_pkg::{
    CreateSessionProfileRequest, SessionProfileDetail, SessionProfileItemDraft, SessionProfilePrepareState as State, UpdateSessionProfileRequest,
};
use orq_session_profiles_1::session_profiles::store::SessionProfileStoreOptions;
use rt::LocalBoxFuture;
use rt::fs::WatchOptions;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::OnceCell;

const SECRET: &str = "ghp_THE_SECRET_TOKEN_VALUE";
const CLAUDE: SessionProfileAgentId = SessionProfileAgentId::Claude;
const CODEX: SessionProfileAgentId = SessionProfileAgentId::Codex;
const GROK: SessionProfileAgentId = SessionProfileAgentId::Grok;

/// The agent homes of a daemon user at `home`.
pub(in crate::session_profiles) fn homes_in(home: &str) -> AgentHomes {
    let at = |path: &str| join(&[home, path]);
    AgentHomes {
        home: home.to_owned(),
        claude_dir: at(".claude"),
        claude_json: at(".claude.json"),
        codex_home: at(".codex"),
        grok_home: at(".grok"),
        opencode_dir: at(".config/opencode"),
        agents_skills_dir: at(".agents/skills"),
    }
}

/// A logger that keeps its lines.
#[derive(Default)]
pub(in crate::session_profiles) struct Logs(RefCell<Vec<String>>);
impl Logs {
    pub(in crate::session_profiles) fn lines(&self) -> Vec<String> {
        self.0.borrow().clone()
    }
    fn any(&self, text: &str) -> bool {
        self.0.borrow().iter().any(|line| line.contains(text))
    }
}
impl SessionProfilePrepareLogger for Logs {
    fn info(&self, message: &str) {
        self.0.borrow_mut().push(message.to_owned());
    }
    fn warn(&self, message: &str) {
        self.0.borrow_mut().push(message.to_owned());
    }
}

/// Runs inside a fake's `prepare` after its file is written; an error fails the preparation.
type During = Rc<dyn Fn(SessionProfilePrepareContext) -> LocalBoxFuture<'static, rt::Result<()>>>;

fn during<F: Future<Output = rt::Result<()>> + 'static>(run: impl Fn(SessionProfilePrepareContext) -> F + 'static) -> Option<During> {
    Some(Rc::new(move |ctx| Box::pin(run(ctx))))
}

/// A preparer that writes `content.txt` (revision + prepared dir) and records every call.
struct FakePreparer {
    agent: SessionProfileAgentId,
    per_account: bool,
    version: &'static str,
    inputs: Vec<String>,
    during: Option<During>,
    /// The version dir [`SessionProfilePreparer::unusable_reason`] refuses.
    broken: RefCell<Option<String>>,
    calls: RefCell<Vec<SessionProfilePrepareContext>>,
    running: Cell<usize>,
    max_running: Cell<usize>,
}
impl FakePreparer {
    fn of(agent: SessionProfileAgentId) -> Self {
        Self {
            agent,
            per_account: false,
            version: "0",
            inputs: Vec::new(),
            during: None,
            broken: RefCell::default(),
            calls: RefCell::default(),
            running: Cell::default(),
            max_running: Cell::default(),
        }
    }
    fn calls(&self) -> usize {
        self.calls.borrow().len()
    }
    fn call(&self, index: usize) -> SessionProfilePrepareContext {
        self.calls.borrow()[index].clone()
    }
}
#[async_trait(?Send)]
impl SessionProfilePreparer for FakePreparer {
    fn agent(&self) -> SessionProfileAgentId {
        self.agent
    }
    fn per_account(&self) -> bool {
        self.per_account
    }
    fn version(&self) -> String {
        self.version.to_owned()
    }
    fn inputs(&self, _: &SessionProfilePrepareInputsContext) -> Vec<String> {
        self.inputs.clone()
    }
    async fn prepare(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<PreparedSections> {
        self.calls.borrow_mut().push(ctx.clone());
        self.running.set(self.running.get() + 1);
        self.max_running.set(self.max_running.get().max(self.running.get()));
        let content = format!("{}\n{}\n", ctx.resolved.revision, ctx.prepared_dir);
        let mut done = fs::write_file(&join(&[&ctx.staging_dir, "content.txt"]), content).await;
        if let (Ok(()), Some(during)) = (&done, &self.during) {
            done = during(ctx.clone()).await;
        }
        self.running.set(self.running.get() - 1);
        done.map(|()| match self.agent {
            CODEX => PreparedSections::Codex(CodexPreparedSection::default()),
            _ => PreparedSections::Claude(ClaudePreparedSection::default()),
        })
    }
    async fn unusable_reason(&self, prepared_dir: &str) -> rt::Result<Option<String>> {
        Ok((self.broken.borrow().as_deref() == Some(prepared_dir)).then(|| "its state DB is missing".to_owned()))
    }
}

fn preparers(fakes: &[&Rc<FakePreparer>]) -> SessionProfilePreparers {
    let of = |agent| {
        let fake = fakes.iter().find(|fake| fake.agent == agent)?;
        Some((*fake).clone() as Rc<dyn SessionProfilePreparer>)
    };
    SessionProfilePreparers { claude: of(CLAUDE), codex: of(CODEX), grok: of(GROK), opencode: None }
}

struct Harness {
    appdir: Rc<TempDir>,
    homes: AgentHomes,
    service: Rc<SessionProfileService>,
    lifecycle: Rc<SessionProfileLifecycle>,
    events: Rc<RefCell<Vec<SessionProfilePrepareStatusResponse>>>,
    logs: Rc<Logs>,
    options: SessionProfileLifecycleOptions,
}

async fn setup(fakes: &[&Rc<FakePreparer>]) -> Harness {
    setup_with(fakes, |_| {}).await
}

async fn setup_with(fakes: &[&Rc<FakePreparer>], configure: impl Fn(&mut SessionProfileLifecycleOptions)) -> Harness {
    let appdir = Rc::new(temp_dir("orq-session-profile-lifecycle-"));
    let homes = homes_in(&appdir.join("home"));
    let store = SessionProfileStore::new(SessionProfileStoreOptions { appdir: appdir.path().to_owned(), ..Default::default() });
    store.init().await.unwrap();
    let logs = Rc::new(Logs::default());
    let accounts = appdir.clone();
    let account_home = move |agent: SessionProfileAgentId, account_id: &str| {
        account_id.starts_with("acc").then(|| accounts.join(&format!("accounts/{agent}/{account_id}/home")))
    };
    let mut options = SessionProfileLifecycleOptions::new(appdir.path(), store.clone(), homes.clone(), Rc::new(account_home));
    options.preparers = Some(preparers(fakes));
    options.logger = Some(logs.clone());
    configure(&mut options);
    let events = Rc::default();
    let lifecycle = make(options.clone(), &events);
    let prepare_status = Some(lifecycle.prepare_status_source());
    let service = SessionProfileService::new(SessionProfileServiceOptions { prepare_status, ..SessionProfileServiceOptions::new(store) });
    Harness { appdir, homes, service, lifecycle, events, logs, options }
}

fn make(options: SessionProfileLifecycleOptions, events: &Rc<RefCell<Vec<SessionProfilePrepareStatusResponse>>>) -> Rc<SessionProfileLifecycle> {
    let lifecycle = SessionProfileLifecycle::new(options);
    let events = events.clone();
    lifecycle.events.prepare_status.on(move |payload| events.borrow_mut().push(payload.clone()));
    lifecycle
}

impl Harness {
    /// Another lifecycle over the same store and appdir.
    fn make(&self, configure: impl FnOnce(&mut SessionProfileLifecycleOptions)) -> Rc<SessionProfileLifecycle> {
        let mut options = self.options.clone();
        configure(&mut options);
        make(options, &self.events)
    }
    fn make_with(&self, fakes: &[&Rc<FakePreparer>]) -> Rc<SessionProfileLifecycle> {
        self.make(|options| options.preparers = Some(preparers(fakes)))
    }
    async fn create(&self, name: &str) -> SessionProfileDetail {
        self.service.create(CreateSessionProfileRequest { name: name.into(), ..Default::default() }).await.unwrap()
    }
    /// Another revision of the profile; that revision.
    async fn describe(&self, profile: &SessionProfileDetail, description: &str) -> SessionProfileDetail {
        let description = Some(description.to_owned());
        let request = UpdateSessionProfileRequest { revision: profile.revision.clone(), description, ..Default::default() };
        self.service.update(&profile.id, request).await.unwrap()
    }
    async fn remove(&self, profile: &SessionProfileDetail) {
        self.service.remove(&profile.id, &profile.revision, Default::default()).await.unwrap();
    }
    fn root(&self) -> String {
        session_profile_prepared_root_dir(&self.appdir)
    }
    fn staging(&self) -> String {
        session_profile_staging_dir(&self.appdir)
    }
    fn key_dir(&self, profile: &SessionProfileDetail, agent: &str, account_key: &str) -> String {
        session_profile_prepared_key_dir(&self.appdir, &profile.id, agent, account_key).unwrap()
    }
}

/// `lifecycle.ensureReady(…)`, running whether or not it is awaited.
fn launch(
    lifecycle: &Rc<SessionProfileLifecycle>,
    profile_id: &str,
    agent: SessionProfileAgentId,
    account_id: Option<&str>,
) -> Promise<rt::Result<SessionProfileReady>> {
    let (lifecycle, profile_id, account_id) = (lifecycle.clone(), profile_id.to_owned(), account_id.map(str::to_owned));
    rt::spawn(async move { lifecycle.ensure_ready(&profile_id, agent, account_id.as_deref()).await })
}

async fn claude_ready(lifecycle: &Rc<SessionProfileLifecycle>, profile_id: &str) -> SessionProfileReady {
    launch(lifecycle, profile_id, CLAUDE, None).await.unwrap()
}

/// `<code>: <message>` of the refusal.
fn code(result: rt::Result<SessionProfileReady>) -> String {
    let error = result.expect_err("a refusal");
    let refusal = error.downcast_ref::<SessionProfileError>().unwrap_or_else(|| panic!("{error}"));
    format!("{}: {}", refusal.code, refusal.message)
}

async fn exists(path: &str) -> bool {
    fs::stat(path).await.is_ok()
}

async fn sorted_entries(dir: &str) -> Vec<String> {
    let mut names = fs::readdir(dir).await.unwrap();
    names.sort();
    names
}

/// The version dirs of a key, sorted.
async fn versions_of(key_dir: &str) -> Vec<String> {
    let mut versions: Vec<_> =
        list_dirs(key_dir).await.iter().filter(|name| name.starts_with("v-")).map(|name| join(&[key_dir, name])).collect();
    versions.sort();
    versions
}

fn status_of(lifecycle: &SessionProfileLifecycle, profile_id: &str, agent: SessionProfileAgentId) -> SessionProfilePrepareStatus {
    lifecycle.status(profile_id).into_iter().find(|entry| entry.agent == agent).unwrap()
}

/// A leases source whose answer the test controls; `fail` makes `in_use()` fail.
#[derive(Default)]
struct Leases {
    set: RefCell<IndexSet<String>>,
    fail: Cell<bool>,
    unavailable: Cell<bool>,
    calls: Cell<usize>,
    /// Resolved by the next read, once answered.
    read: RefCell<Option<Deferred<()>>>,
    available: Emitter<()>,
}
impl Leases {
    fn add(&self, dir: &str) {
        self.set.borrow_mut().insert(dir.to_owned());
    }
}
#[async_trait(?Send)]
impl PreparedDirLeases for Leases {
    async fn in_use(&self) -> rt::Result<IndexSet<String>> {
        self.calls.set(self.calls.get() + 1);
        if self.fail.get() {
            return Err(rt::Error::new("agent host unreachable"));
        }
        let answer = self.set.borrow().clone();
        if let Some(read) = self.read.borrow_mut().take() {
            read.resolve(());
        }
        Ok(answer)
    }
    fn available(&self) -> bool {
        !self.unavailable.get()
    }
    fn on_available(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        Some(self.available.on(move |()| listener()))
    }
}

/// The options of a lifecycle that collects at once what `leases` does not name.
fn collecting(leases: &Rc<Leases>) -> impl Fn(&mut SessionProfileLifecycleOptions) + use<> {
    let leases = leases.clone();
    move |options| {
        options.leases = Some(leases.clone());
        options.handout_grace_ms = Some(0);
    }
}

/// A clock the test moves.
#[derive(Clone)]
struct Clock(Rc<Cell<i64>>);
impl Clock {
    fn new() -> Self {
        Self(Rc::new(Cell::new(rt::date::parse_ms("2026-10-18T10:00:00Z").unwrap())))
    }
    fn now(&self) -> Option<Rc<dyn Fn() -> Date>> {
        let ms = self.0.clone();
        Some(Rc::new(move || Date::from_ms(ms.get())))
    }
    fn advance(&self, by: i64) {
        self.0.set(self.0.get() + by);
    }
}

/// A public status receipt, subscribed before checking the current state (not checked when `future`).
fn prepared(lifecycle: &Rc<SessionProfileLifecycle>, profile_id: &str, agent: SessionProfileAgentId, future: bool) -> Promise<()> {
    let done = Deferred::new();
    let (settled, source, id) = (done.clone(), Rc::downgrade(lifecycle), profile_id.to_owned());
    let check = move || {
        if source.upgrade().is_some_and(|lifecycle| status_of(&lifecycle, &id, agent).state == State::Ready) {
            settled.resolve(());
        }
    };
    if !future {
        check();
    }
    let id = profile_id.to_owned();
    lifecycle.events.prepare_status.on(move |event| {
        if event.profile_id == id {
            check();
        }
    });
    done.promise()
}

/// Observes actual filesystem effects without polling or a lifecycle-wide test drain.
fn file_state(directory: &str, ready: impl AsyncFn() -> bool + 'static) -> Promise<()> {
    let done = Deferred::new();
    let (settled, ready) = (done.clone(), Rc::new(ready));
    let check = Rc::new(move || {
        let (settled, ready) = (settled.clone(), ready.clone());
        rt::spawn(async move {
            if !settled.is_settled() && ready().await {
                settled.resolve(());
            }
        })
        .detach();
    });
    let on_change = check.clone();
    let watcher = fs::watch(directory, WatchOptions { recursive: true, ..Default::default() }, move |_| on_change()).unwrap();
    check();
    let settled = done.promise();
    rt::spawn(async move {
        settled.await;
        watcher.close();
    })
}

/// Resolves once `path` is gone.
fn gone(root: &str, path: String) -> Promise<()> {
    file_state(root, async move || !exists(&path).await)
}

fn pointer(prepared_dir: &str) -> String {
    join(&[&dirname(prepared_dir), "current.json"])
}

/// prepares atomically for the final path and answers the ready dir
#[rt::test]
async fn prepares_atomically_for_the_final_path_and_answers_the_ready_dir() {
    let claude = Rc::new(FakePreparer::of(CLAUDE));
    let h = setup(&[&claude]).await;
    let profile = h.create("Dev").await;
    let ready = launch(&h.lifecycle, &profile.id, CLAUDE, Some("acc-ignored")).await.unwrap();
    let key_dir = h.key_dir(&profile, "claude", "shared");
    let version = read_current_version(&key_dir).await.unwrap();
    assert!(rt::re!(r"^v-[0-9a-f]{12}-[0-9a-z]+-[0-9a-f]{8}$").test(&version), "{version}");
    let dir = join(&[&key_dir, &version]);
    let expected = SessionProfileReady {
        profile_id: profile.id.clone(),
        agent: CLAUDE,
        account_key: "shared".into(),
        revision: "1".into(),
        prepared_dir: dir.clone(),
    };
    assert_eq!(ready, expected);
    // Path contract: built in staging, told the final versioned path, renamed there.
    let call = claude.call(0);
    assert_eq!(call.prepared_dir, dir);
    assert_eq!(call.previous_prepared_dir, None);
    assert_ne!(call.staging_dir, dir);
    assert_eq!(call.account_home, None);
    assert_eq!(sorted_entries(&key_dir).await, ["current.json", &version]);
    assert_eq!(fs::read_file_to_string(&join(&[&dir, "content.txt"])).await.unwrap(), format!("1\n{dir}\n"));
    let expected = ExpectedPreparedManifest { profile_id: &profile.id, revision: "1" };
    let manifest = read_prepared_manifest::<ClaudePreparedSection>(&dir, expected).await.unwrap();
    assert!(rt::re!(r"^[0-9a-f]{64}$").test(&manifest.fingerprint.unwrap()));
    assert!(sorted_entries(&h.staging()).await.is_empty());
    assert_eq!(fs::stat(&dir).await.unwrap().mode & 0o777, 0o700);

    // Current: no second preparation.
    claude_ready(&h.lifecycle, &profile.id).await;
    assert_eq!(claude.calls(), 1);
    let state = |agents: &[SessionProfilePrepareStatus]| agents.iter().find(|status| status.agent == CLAUDE).unwrap().state;
    let states: Vec<_> = h.events.borrow().iter().map(|event| state(&event.agents)).collect();
    assert_eq!(states, [State::Preparing, State::Ready]);
    assert_eq!(state(&h.service.get(&profile.id).await.unwrap().preparation), State::Ready);
}

/// refuses an agent without a preparer and reports it not-prepared with the reason
#[rt::test]
async fn refuses_an_agent_without_a_preparer() {
    let h = setup(&[]).await;
    let profile = h.create("Dev").await;
    let refusal = code(launch(&h.lifecycle, &profile.id, GROK, None).await);
    assert!(refusal.starts_with("PROFILE_UNSUPPORTED_AGENT: ") && refusal.contains("Grok"), "{refusal}");
    let status = status_of(&h.lifecycle, &profile.id, GROK);
    assert_eq!(status.state, State::NotPrepared);
    assert!(status.reason.unwrap().contains("not supported"));
    assert!(code(launch(&h.lifecycle, "no-such-profile", CLAUDE, None).await).starts_with("PROFILE_UNSUPPORTED_AGENT"));
}

/// answers PROFILE_NOT_FOUND for an unknown profile
#[rt::test]
async fn answers_profile_not_found_for_an_unknown_profile() {
    let h = setup(&[&Rc::new(FakePreparer::of(CLAUDE))]).await;
    for id in ["no-such-profile", "../evil"] {
        assert!(code(launch(&h.lifecycle, id, CLAUDE, None).await).starts_with("PROFILE_NOT_FOUND"), "{id}");
    }
}

/// keeps the previous ready dir when a preparation fails, reports the reason and never leaks a secret
#[rt::test]
async fn keeps_the_previous_ready_dir_when_a_preparation_fails() {
    let fail = Rc::new(Cell::new(false));
    let failing = fail.clone();
    let run = move |ctx: SessionProfilePrepareContext| {
        let failing = failing.get();
        async move {
            let token = ctx.resolved.mcp_servers.first().and_then(|server| server.env.get("GITHUB_TOKEN"));
            if failing { Err(rt::Error::new(format!("MCP server failed with token {}", token.unwrap()))) } else { Ok(()) }
        }
    };
    let claude = Rc::new(FakePreparer { during: during(run), ..FakePreparer::of(CLAUDE) });
    let h = setup(&[&claude]).await;
    let created = h.create("Dev").await;
    let mcp: SessionProfileItemDraft = json::from_value(json!({
        "kind": "mcp",
        "agents": "all",
        "mcp": { "name": "github", "transport": "stdio", "command": "gh-mcp", "env": [{ "key": "GITHUB_TOKEN", "value": SECRET }] },
    }))
    .unwrap();
    let profile = h.service.create_item(&created.id, &created.revision, mcp).await.unwrap().profile;
    let first = claude_ready(&h.lifecycle, &profile.id).await;
    assert_eq!(first.revision, "2");

    fail.set(true);
    let updated = h.describe(&profile, "changed").await;
    let message = code(launch(&h.lifecycle, &profile.id, CLAUDE, None).await);
    assert!(message.starts_with("PROFILE_NOT_READY: MCP server failed with token •••"), "{message}");
    assert!(!message.contains(SECRET));

    // The previous ready dir is intact; staging is empty.
    let content = fs::read_file_to_string(&join(&[&first.prepared_dir, "content.txt"])).await.unwrap();
    assert_eq!(content, format!("2\n{}\n", first.prepared_dir));
    let expected = ExpectedPreparedManifest { profile_id: &profile.id, revision: "2" };
    read_prepared_manifest::<ClaudePreparedSection>(&first.prepared_dir, expected).await.unwrap();
    assert!(sorted_entries(&h.staging()).await.is_empty());

    let status = status_of(&h.lifecycle, &profile.id, CLAUDE);
    assert_eq!(status.state, State::Failed);
    assert!(status.reason.unwrap().contains("token •••"));
    let last = h.events.borrow().last().cloned().unwrap();
    assert_eq!(last.revision, updated.revision);
    assert_eq!(last.agents.iter().find(|entry| entry.agent == CLAUDE).unwrap().state, State::Failed);
    assert!(!json::stringify(&*h.events.borrow()).contains(SECRET), "no secret in events");
    assert!(!h.logs.any(SECRET), "no secret in logs");
    assert!(h.logs.any("failed: MCP server failed with token •••"));

    // A launch retries a failure (no job in flight); fixed → ready again.
    fail.set(false);
    assert_eq!(claude_ready(&h.lifecycle, &profile.id).await.revision, updated.revision);
    assert_eq!(status_of(&h.lifecycle, &profile.id, CLAUDE).state, State::Ready);
}

/// A Claude fake that signals `started`, then waits for `gate`, then answers `outcome`.
fn gated(started: &Deferred<()>, gate: &Deferred<()>, outcome: rt::Result<()>) -> Rc<FakePreparer> {
    let (started, gate) = (started.clone(), gate.promise());
    let run = move |_| {
        started.resolve(());
        let (gate, outcome) = (gate.clone(), outcome.clone());
        async move {
            gate.await;
            outcome
        }
    };
    Rc::new(FakePreparer { during: during(run), ..FakePreparer::of(CLAUDE) })
}

/// dedupes launches onto the preparation in flight
#[rt::test]
async fn dedupes_launches_onto_the_preparation_in_flight() {
    let (started, gate) = (Deferred::new(), Deferred::new());
    let claude = gated(&started, &gate, Ok(()));
    let h = setup(&[&claude]).await;
    let profile = h.create("Dev").await;
    let a = launch(&h.lifecycle, &profile.id, CLAUDE, None);
    let b = launch(&h.lifecycle, &profile.id, CLAUDE, None);
    started.promise().await;
    let c = launch(&h.lifecycle, &profile.id, CLAUDE, None);
    assert_eq!(status_of(&h.lifecycle, &profile.id, CLAUDE).state, State::Preparing);
    gate.resolve(());
    let results = rt::promise::all([a, b, c]).await.unwrap();
    assert_eq!(claude.calls(), 1);
    assert!(results.iter().all(|result| result.prepared_dir == results[0].prepared_dir && result.revision == "1"));
}

/// answers a waiting launch with the failure in flight instead of retrying
#[rt::test]
async fn answers_a_waiting_launch_with_the_failure_in_flight() {
    let (started, gate) = (Deferred::new(), Deferred::new());
    let claude = gated(&started, &gate, Err(rt::Error::new("validation failed")));
    let h = setup(&[&claude]).await;
    let profile = h.create("Dev").await;
    let a = launch(&h.lifecycle, &profile.id, CLAUDE, None);
    started.promise().await;
    let b = launch(&h.lifecycle, &profile.id, CLAUDE, None);
    gate.resolve(());
    for launched in [a, b] {
        assert!(code(launched.await).starts_with("PROFILE_NOT_READY: validation failed"));
    }
    assert_eq!(claude.calls(), 1);
}

/// serializes one key, runs different keys concurrently, and caps them globally
#[rt::test]
async fn serializes_one_key_and_caps_concurrent_keys() {
    let gates: Rc<[Deferred<()>; 3]> = Rc::new(std::array::from_fn(|_| Deferred::new()));
    let starts: Rc<[Deferred<()>; 3]> = Rc::new(std::array::from_fn(|_| Deferred::new()));
    let n = Cell::new(0);
    let (all_gates, all_starts) = (gates.clone(), starts.clone());
    let run = move |_| {
        let i = n.replace(n.get() + 1);
        if let Some(start) = all_starts.get(i) {
            start.resolve(());
        }
        let gate = all_gates.get(i).map(Deferred::promise);
        async move {
            if let Some(gate) = gate {
                gate.await;
            }
            Ok(())
        }
    };
    let claude = Rc::new(FakePreparer { during: during(run), ..FakePreparer::of(CLAUDE) });
    let h = setup_with(&[&claude], |options| options.concurrency = Some(2)).await;
    let one = h.create("One").await;
    let two = h.create("Two").await;
    let three = h.create("Three").await;

    // Same key: `mark_stale` while preparing queues behind, never overlaps.
    let first = launch(&h.lifecycle, &one.id, CLAUDE, None);
    starts[0].promise().await;
    h.lifecycle.mark_stale(&one.id, CLAUDE, None);
    // Another key runs at once (slot 2 of 2) …
    let second = launch(&h.lifecycle, &two.id, CLAUDE, None);
    starts[1].promise().await;
    // … a third waits for a slot.
    let third = launch(&h.lifecycle, &three.id, CLAUDE, None);
    assert_eq!(claude.calls(), 2);
    gates[0].resolve(());
    first.await.unwrap();
    starts[2].promise().await; // the freed slot goes to the next waiter
    gates[1].resolve(());
    gates[2].resolve(());
    second.await.unwrap();
    third.await.unwrap();
    claude_ready(&h.lifecycle, &one.id).await;
    assert_eq!(claude.calls(), 4); // + the `mark_stale` re-preparation of `one`
    assert_eq!(claude.calls.borrow().iter().filter(|ctx| ctx.resolved.profile_id == one.id).count(), 2);
    assert_eq!(claude.max_running.get(), 2);
}

/// re-prepares on a revision, preparer version, CLI version or Global input change
#[rt::test]
async fn re_prepares_when_what_it_was_prepared_from_changed() {
    let h = setup(&[&Rc::new(FakePreparer::of(CLAUDE))]).await;
    let input = h.appdir.write("home/.claude/settings.json", r#"{"model":"a"}"#);
    let cli = Rc::new(RefCell::new("1.0.0"));
    let make = |version| {
        let preparer = Rc::new(FakePreparer { version, inputs: vec![input.clone()], ..FakePreparer::of(CLAUDE) });
        let lifecycle = h.make(|options| {
            options.preparers = Some(preparers(&[&preparer]));
            let cli = cli.clone();
            options.cli_version = Some(Rc::new(move |_| Some(cli.borrow().to_string())));
        });
        (preparer, lifecycle)
    };
    let profile = h.create("Dev").await;
    let (v1, lifecycle) = make("1");
    lifecycle.attach(&h.service.events);
    claude_ready(&lifecycle, &profile.id).await;
    assert_eq!(v1.calls(), 1);

    // Revision: the service's `changed` re-prepares in the background.
    h.describe(&profile, "x").await;
    prepared(&lifecycle, &profile.id, CLAUDE, false).await;
    assert_eq!(v1.calls(), 2);
    assert_eq!(v1.call(1).resolved.revision, "2");

    // Global input: an unrelated change is a no-op; a content change re-prepares.
    lifecycle.global_config_changed(CLAUDE);
    claude_ready(&lifecycle, &profile.id).await;
    assert_eq!(v1.calls(), 2);
    fs::write_file(&input, r#"{"model":"b"}"#).await.unwrap();
    let refreshed = prepared(&lifecycle, &profile.id, CLAUDE, true);
    lifecycle.global_config_changed(CLAUDE);
    refreshed.await;
    assert_eq!(v1.calls(), 3);
    // An input that disappears counts as a change too.
    fs::unlink(&input).await.unwrap();
    claude_ready(&lifecycle, &profile.id).await;
    assert_eq!(v1.calls(), 4);

    // CLI version.
    *cli.borrow_mut() = "1.1.0";
    claude_ready(&lifecycle, &profile.id).await;
    assert_eq!(v1.calls(), 5);
    lifecycle.stop();

    // Preparer version: a new build reads the dir on disk as stale.
    let (v2, lifecycle) = make("2");
    claude_ready(&lifecycle, &profile.id).await;
    assert_eq!(v2.calls(), 1);
    let (same, lifecycle) = make("2");
    claude_ready(&lifecycle, &profile.id).await;
    assert_eq!(same.calls(), 0, "a fresh lifecycle reuses a current dir from disk");
}

/// prepares a new profile in the background and removes a deleted one after its jobs settle
#[rt::test]
async fn prepares_a_new_profile_and_removes_a_deleted_one_after_its_jobs_settle() {
    let (started, gate, hold) = (Deferred::new(), Deferred::new(), Rc::new(Cell::new(false)));
    let (start, wait, held) = (started.clone(), gate.promise(), hold.clone());
    let run = move |_| {
        let gate = held.get().then(|| {
            start.resolve(());
            wait.clone()
        });
        async move {
            if let Some(gate) = gate {
                gate.await;
            }
            Ok(())
        }
    };
    let claude = Rc::new(FakePreparer { during: during(run), ..FakePreparer::of(CLAUDE) });
    let codex = Rc::new(FakePreparer { per_account: true, ..FakePreparer::of(CODEX) });
    let collect = collecting(&Rc::default());
    let h = setup_with(&[&claude, &codex], move |options| {
        options.default_account_id = Some(Rc::new(|agent| (agent == CODEX).then(|| "acc-1".to_owned())));
        collect(options);
    })
    .await;
    h.lifecycle.attach(&h.service.events);
    let profile = h.create("Dev").await;
    prepared(&h.lifecycle, &profile.id, CLAUDE, false).await;
    prepared(&h.lifecycle, &profile.id, CODEX, false).await;
    assert_eq!((claude.calls(), codex.calls()), (1, 1));
    assert_eq!(codex.call(0).account_key, "acc-1");
    assert_eq!(codex.call(0).account_home, Some(h.appdir.join("accounts/codex/acc-1/home")));
    let root = join(&[&h.root(), &profile.id]);
    assert!(exists(&join(&[&root, "claude", "shared"])).await);
    assert!(exists(&join(&[&root, "codex", "acc-1"])).await);

    // Delete while a re-preparation is in flight: removal waits, nothing is recreated.
    hold.set(true);
    let changed = h.describe(&profile, "x").await;
    started.promise().await;
    h.remove(&changed).await;
    assert!(code(launch(&h.lifecycle, &profile.id, CLAUDE, None).await).starts_with("PROFILE_NOT_FOUND"));
    let removed = gone(&h.root(), root.clone());
    gate.resolve(());
    h.lifecycle.gc().await;
    removed.await;
    assert!(!exists(&root).await);
    assert!(sorted_entries(&h.staging()).await.is_empty());
}

/// keys per account for a perAccount preparer and aggregates their status
#[rt::test]
async fn keys_per_account_and_aggregates_their_status() {
    let run = async |ctx: SessionProfilePrepareContext| {
        if ctx.account_key == "acc-bad" { Err(rt::Error::new("initialize failed")) } else { Ok(()) }
    };
    let codex = Rc::new(FakePreparer { per_account: true, during: during(run), ..FakePreparer::of(CODEX) });
    let h = setup(&[&codex]).await;
    let profile = h.create("Dev").await;
    let system = launch(&h.lifecycle, &profile.id, CODEX, None).await.unwrap();
    assert_eq!(system.account_key, "system");
    assert_eq!(codex.call(0).account_home.as_ref(), Some(&h.homes.codex_home));
    assert_eq!(launch(&h.lifecycle, &profile.id, CODEX, Some("system")).await.unwrap().prepared_dir, system.prepared_dir);
    let one = launch(&h.lifecycle, &profile.id, CODEX, Some("acc-1")).await.unwrap();
    assert_eq!(dirname(&one.prepared_dir), h.key_dir(&profile, "codex", "acc-1"));
    assert_eq!(status_of(&h.lifecycle, &profile.id, CODEX).state, State::Ready);

    let refusal = code(launch(&h.lifecycle, &profile.id, CODEX, Some("gone")).await);
    assert!(refusal.starts_with("PROFILE_NOT_READY: The account \"gone\" no longer exists"), "{refusal}");
    let refusal = code(launch(&h.lifecycle, &profile.id, CODEX, Some("acc-bad")).await);
    assert!(refusal.starts_with("PROFILE_NOT_READY: initialize failed"), "{refusal}");
    let status = status_of(&h.lifecycle, &profile.id, CODEX);
    assert_eq!((status.state, status.reason.as_deref()), (State::Failed, Some("initialize failed")));
}

/// re-prepares a key marked stale (Codex re-seed)
#[rt::test]
async fn re_prepares_a_key_marked_stale() {
    let codex = Rc::new(FakePreparer { per_account: true, ..FakePreparer::of(CODEX) });
    let h = setup(&[&codex]).await;
    let profile = h.create("Dev").await;
    launch(&h.lifecycle, &profile.id, CODEX, Some("acc-1")).await.unwrap();
    h.lifecycle.mark_stale(&profile.id, CODEX, Some("acc-1"));
    for _ in 0..2 {
        launch(&h.lifecycle, &profile.id, CODEX, Some("acc-1")).await.unwrap();
        assert_eq!(codex.calls(), 2);
    }
}

/// re-prepares a current version its preparer calls unusable (Codex: state DB gone) and hands preparers the CLI binary
#[rt::test]
async fn re_prepares_an_unusable_current_version() {
    let codex = Rc::new(FakePreparer { per_account: true, ..FakePreparer::of(CODEX) });
    let h = setup_with(&[&codex], |options| options.cli_bin = Some(Rc::new(|agent| Some(format!("/opt/bin/{agent}"))))).await;
    let profile = h.create("Dev").await;
    let first = launch(&h.lifecycle, &profile.id, CODEX, Some("acc-1")).await.unwrap();
    assert_eq!(codex.call(0).cli_bin.as_deref(), Some("/opt/bin/codex"));
    // Usable: answered as is.
    assert_eq!(launch(&h.lifecycle, &profile.id, CODEX, Some("acc-1")).await.unwrap().prepared_dir, first.prepared_dir);
    assert_eq!(codex.calls(), 1);
    // Unusable: a NEW version, never the broken one.
    *codex.broken.borrow_mut() = Some(first.prepared_dir.clone());
    let second = launch(&h.lifecycle, &profile.id, CODEX, Some("acc-1")).await.unwrap();
    assert_ne!(second.prepared_dir, first.prepared_dir);
    assert_eq!(codex.calls(), 2);
    assert!(h.logs.any("cannot be used (its state DB is missing)"));
}

/// cleans staging at boot, drops prepared dirs of deleted profiles and re-prepares stale ones
#[rt::test]
async fn cleans_up_at_boot_and_re_prepares_stale_dirs() {
    let leases: Rc<Leases> = Rc::default();
    let h = setup_with(&[&Rc::new(FakePreparer::of(CLAUDE))], |options| options.leases = Some(leases.clone())).await;
    let profile = h.create("Dev").await;
    claude_ready(&h.lifecycle, &profile.id).await;
    let leftover = join(&[&h.staging(), "leftover.claude.shared.x", "skills"]);
    fs::mkdir(&leftover, MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&join(&[&leftover, "a"]), "half").await.unwrap();
    let orphan = join(&[&h.root(), "gone-profile", "claude", "shared"]);
    fs::mkdir(&join(&[&orphan, "v-0123456789ab-k1-deadbeef"]), MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&join(&[&orphan, "current.json"]), r#"{"schema":1,"version":"v-0123456789ab-k1-deadbeef"}"#).await.unwrap();

    let preparer = Rc::new(FakePreparer { version: "2", ..FakePreparer::of(CLAUDE) });
    let booted = h.make_with(&[&preparer]);
    booted.start().await.unwrap();
    assert!(sorted_entries(&h.staging()).await.is_empty());
    assert!(!exists(&join(&[&orphan, "current.json"])).await, "a deleted profile's pointer goes at once");
    assert_ne!(status_of(&booted, &profile.id, CLAUDE).state, State::NotPrepared);
    claude_ready(&booted, &profile.id).await;
    booted.gc().await;
    // The boot's own pass may still be the one removing the emptied parents.
    gone(&h.root(), join(&[&h.root(), "gone-profile"])).await;
    assert_eq!(preparer.calls(), 1, "the stale dir (older preparer version) is re-prepared in the background");
    assert_eq!(status_of(&booted, &profile.id, CLAUDE).state, State::Ready);

    // A second boot with the same version finds it current.
    let again = Rc::new(FakePreparer { version: "2", ..FakePreparer::of(CLAUDE) });
    let rebooted = h.make_with(&[&again]);
    rebooted.start().await.unwrap();
    claude_ready(&rebooted, &profile.id).await;
    assert_eq!(again.calls(), 0);
}

/// Not in TS, whose boot is slower than `--version`: a boot before the CLI's version is known finds the prepared version current.
#[rt::test(paused)]
async fn a_boot_waits_for_the_version_the_cli_is_being_asked_for() {
    let known = |version: &Rc<RefCell<Option<String>>>| {
        let version = version.clone();
        Some(Rc::new(move |_| version.borrow().clone()) as AgentLookup)
    };
    let version = Rc::new(RefCell::new(Some("1.0.0".to_owned())));
    let h = setup_with(&[&Rc::new(FakePreparer::of(CLAUDE))], |options| options.cli_version = known(&version)).await;
    let profile = h.create("Dev").await;
    let before = claude_ready(&h.lifecycle, &profile.id).await;

    version.take();
    let detected = Deferred::new();
    let answer = detected.promise();
    let preparer = Rc::new(FakePreparer::of(CLAUDE));
    let booted = h.make(|options| {
        options.preparers = Some(preparers(&[&preparer]));
        options.cli_version_detected = Some(Rc::new(move |_| answer.clone()));
    });
    booted.start().await.unwrap();
    let launched = launch(&booted, &profile.id, CLAUDE, None);
    // The clock is paused: it moves only once nothing else can run.
    assert!(rt::time::timeout(1_000, launched.clone()).await.is_none(), "it waits for the version");
    assert_eq!(status_of(&booted, &profile.id, CLAUDE).state, State::Ready);
    *version.borrow_mut() = Some("1.0.0".to_owned());
    detected.resolve(());
    assert_eq!(launched.await.unwrap().prepared_dir, before.prepared_dir);
    assert_eq!(preparer.calls(), 0);
}

/// refuses launches after stop and passes an aborted signal to preparations in flight
#[rt::test]
async fn refuses_launches_after_stop_and_aborts_preparations_in_flight() {
    let started = Deferred::new();
    let start = started.clone();
    let run = move |ctx: SessionProfilePrepareContext| {
        start.resolve(());
        async move {
            let aborted = Deferred::new();
            let done = aborted.clone();
            ctx.signal.unwrap().on_abort(move |_| {
                done.resolve(());
            });
            aborted.promise().await;
            Err(rt::Error::new("aborted"))
        }
    };
    let claude = Rc::new(FakePreparer { during: during(run), ..FakePreparer::of(CLAUDE) });
    let h = setup(&[&claude]).await;
    let profile = h.create("Dev").await;
    let pending = launch(&h.lifecycle, &profile.id, CLAUDE, None);
    started.promise().await;
    h.lifecycle.stop();
    assert!(code(pending.await).starts_with("PROFILE_NOT_READY"));
    let refusal = code(launch(&h.lifecycle, &profile.id, CLAUDE, None).await);
    assert!(refusal.starts_with("PROFILE_NOT_READY: The daemon is stopping"), "{refusal}");
}

// SessionProfileLifecycle versions and GC

/// publishes every preparation as a new version and never touches an older one
#[rt::test]
async fn publishes_every_preparation_as_a_new_version() {
    let claude = Rc::new(FakePreparer::of(CLAUDE));
    let h = setup(&[&claude]).await;
    let profile = h.create("Dev").await;
    let first = claude_ready(&h.lifecycle, &profile.id).await.prepared_dir;
    let content = join(&[&first, "content.txt"]);
    let before = fs::stat(&content).await.unwrap().mtime_ms();
    h.describe(&profile, "x").await;
    let second = claude_ready(&h.lifecycle, &profile.id).await.prepared_dir;

    assert_ne!(second, first);
    let key_dir = dirname(&first);
    assert_eq!(dirname(&second), key_dir);
    assert_eq!(claude.call(1).previous_prepared_dir.as_ref(), Some(&first));
    assert_eq!(claude.call(1).prepared_dir, second);
    assert_eq!(read_current_version(&key_dir).await, Some(rt::path::basename(&second)));
    // No leases source: the old version stays, byte for byte.
    h.lifecycle.gc().await;
    assert_eq!(fs::read_file_to_string(&content).await.unwrap(), format!("1\n{first}\n"));
    assert_eq!(fs::stat(&content).await.unwrap().mtime_ms(), before);
    let expected = ExpectedPreparedManifest { profile_id: &profile.id, revision: "1" };
    read_prepared_manifest::<ClaudePreparedSection>(&first, expected).await.unwrap();
    let mut both = [first, second];
    both.sort();
    assert_eq!(versions_of(&key_dir).await, both);
}

/// never reuses a version name, even for the same fingerprint at the same instant
#[rt::test]
async fn never_reuses_a_version_name() {
    let claude = Rc::new(FakePreparer::of(CLAUDE));
    let h = setup_with(&[&claude], |options| options.now = Clock::new().now()).await;
    let profile = h.create("Dev").await;
    let mut seen = HashSet::new();
    for _ in 0..5 {
        h.lifecycle.mark_stale(&profile.id, CLAUDE, None);
        seen.insert(claude_ready(&h.lifecycle, &profile.id).await.prepared_dir);
    }
    assert_eq!(claude.calls(), 5);
    assert_eq!(seen.len(), 5);
    assert_eq!(claude.calls.borrow().iter().map(|ctx| ctx.prepared_dir.clone()).collect::<HashSet<_>>(), seen);
}

/// keeps a leased old version, removes it once unleased and after the handout grace
#[rt::test]
async fn keeps_a_leased_old_version_and_removes_it_once_unleased() {
    let (leases, time) = (Rc::<Leases>::default(), Clock::new());
    let h = setup_with(&[&Rc::new(FakePreparer::of(CLAUDE))], |options| {
        options.leases = Some(leases.clone());
        options.now = time.now();
    })
    .await;
    let profile = h.create("Dev").await;
    let v1 = claude_ready(&h.lifecycle, &profile.id).await.prepared_dir;
    h.describe(&profile, "x").await;
    let v2 = claude_ready(&h.lifecycle, &profile.id).await.prepared_dir;
    h.lifecycle.gc().await;
    // v1 was handed out a moment ago (its launch may not hold a lease yet): kept.
    assert!(exists(&v1).await);

    time.advance(SESSION_PROFILE_HANDOUT_GRACE_MS + 1);
    leases.add(&v1);
    h.lifecycle.gc().await;
    assert!(exists(&v1).await, "a leased version survives");

    leases.set.borrow_mut().clear();
    h.lifecycle.gc().await;
    assert!(!exists(&v1).await, "an unleased old version goes");
    assert!(exists(&v2).await, "the current version is never collected");
    assert_eq!(versions_of(&dirname(&v2)).await, [v2]);
    assert!(h.logs.any(&format!("removed unused prepared dir {v1}")));
}

/// re-reads the leases for a key reached after the handout grace (a snapshot that old is stale)
#[rt::test]
async fn re_reads_the_leases_for_a_key_reached_after_the_handout_grace() {
    let (leases, time) = (Rc::<Leases>::default(), Clock::new());
    let (entered, gate) = (Deferred::new(), Rc::new(OnceCell::<Promise<()>>::new()));
    let (enter, hold) = (entered.clone(), gate.clone());
    let run = move |_| {
        let gate = hold.get().cloned();
        if gate.is_some() {
            enter.resolve(());
        }
        async move {
            if let Some(gate) = gate {
                gate.await;
            }
            Ok(())
        }
    };
    let claude = Rc::new(FakePreparer { during: during(run), ..FakePreparer::of(CLAUDE) });
    let h = setup_with(&[&claude], |options| {
        options.leases = Some(leases.clone());
        options.now = time.now();
    })
    .await;
    let profile = h.create("Dev").await;
    let v1 = claude_ready(&h.lifecycle, &profile.id).await.prepared_dir;
    h.describe(&profile, "x").await;
    claude_ready(&h.lifecycle, &profile.id).await;
    h.lifecycle.gc().await;

    // A slow preparation holds the key; a GC pass reads the leases (none) and waits behind it.
    let release = Deferred::new();
    let _ = gate.set(release.promise());
    h.lifecycle.mark_stale(&profile.id, CLAUDE, None);
    entered.promise().await;
    let read = Deferred::new();
    *leases.read.borrow_mut() = Some(read.clone());
    let pass = h.lifecycle.gc();
    read.promise().await;
    // Meanwhile, past the handout grace, a session started on v1 (it is leased now).
    time.advance(SESSION_PROFILE_HANDOUT_GRACE_MS + 1);
    leases.add(&v1);
    release.resolve(());
    pass.await;
    claude_ready(&h.lifecycle, &profile.id).await;
    h.lifecycle.gc().await;
    assert!(exists(&v1).await, "the stale snapshot must not remove a dir leased since");
}

/// removes an unleased old version right after publishing
#[rt::test]
async fn removes_an_unleased_old_version_right_after_publishing() {
    let h = setup_with(&[&Rc::new(FakePreparer::of(CLAUDE))], collecting(&Rc::default())).await;
    let profile = h.create("Dev").await;
    let v1 = claude_ready(&h.lifecycle, &profile.id).await.prepared_dir;
    h.describe(&profile, "x").await;
    let v2 = claude_ready(&h.lifecycle, &profile.id).await.prepared_dir;
    gone(&h.root(), v1.clone()).await;
    assert!(!exists(&v1).await);
    assert_eq!(versions_of(&dirname(&v2)).await, [v2]);
}

/// deletes nothing when inUse() fails or no leases source is wired
#[rt::test]
async fn deletes_nothing_when_the_leases_are_unknown() {
    let leases: Rc<Leases> = Rc::default();
    leases.fail.set(true);
    let h = setup_with(&[&Rc::new(FakePreparer::of(CLAUDE))], collecting(&leases)).await;
    let profile = h.create("Dev").await;
    let v1 = claude_ready(&h.lifecycle, &profile.id).await.prepared_dir;
    h.describe(&profile, "x").await;
    claude_ready(&h.lifecycle, &profile.id).await;
    h.lifecycle.gc().await;
    assert!(leases.calls.get() >= 2);
    assert!(exists(&v1).await);
    assert!(h.logs.any("keeping them all: agent host unreachable"));

    // A lifecycle without a leases source: even a deleted profile's versions stay.
    let plain = h.make(|options| options.leases = None);
    plain.attach(&h.service.events);
    let other = h.create("Other").await;
    let o1 = claude_ready(&plain, &other.id).await.prepared_dir;
    h.remove(&other).await;
    gone(&h.root(), pointer(&o1)).await;
    plain.gc().await;
    assert!(!exists(&pointer(&o1)).await);
    assert!(exists(&o1).await);
    plain.stop();
}

/// Two revisions prepared while the leases are not known, then a boot: the older version is kept. Answers it.
async fn boot_with_unknown_leases(h: &Harness) -> String {
    let profile = h.create("Dev").await;
    let v1 = claude_ready(&h.lifecycle, &profile.id).await.prepared_dir;
    h.describe(&profile, "x").await;
    claude_ready(&h.lifecycle, &profile.id).await;
    h.lifecycle.start().await.unwrap();
    claude_ready(&h.lifecycle, &profile.id).await;
    h.lifecycle.gc().await;
    assert!(exists(&v1).await, "nothing is known yet: kept");
    v1
}

/// collects again once the leases become knowable (the host turned healthy after boot)
#[rt::test]
async fn collects_again_once_the_leases_become_knowable() {
    let leases: Rc<Leases> = Rc::default();
    leases.fail.set(true); // boot: the agent host is not adopted yet
    let h = setup_with(&[&Rc::new(FakePreparer::of(CLAUDE))], collecting(&leases)).await;
    let v1 = boot_with_unknown_leases(&h).await;

    leases.fail.set(false);
    let collected = gone(&h.root(), v1.clone());
    leases.available.emit(&());
    collected.await;
    assert!(!exists(&v1).await, "collected as soon as the leases can be read");
    h.lifecycle.stop();
}

/// skips quietly while the host is not adopted yet, then collects once it is (no boot false alarm)
#[rt::test]
async fn skips_quietly_while_the_host_is_not_adopted_yet() {
    let leases: Rc<Leases> = Rc::default();
    leases.unavailable.set(true);
    let h = setup_with(&[&Rc::new(FakePreparer::of(CLAUDE))], collecting(&leases)).await;
    let v1 = boot_with_unknown_leases(&h).await;
    assert!(!h.logs.any("cannot tell which prepared dirs"), "and no warning is logged for it");

    leases.unavailable.set(false);
    let collected = gone(&h.root(), v1.clone());
    leases.available.emit(&());
    collected.await;
    assert!(!exists(&v1).await, "collected once the host is adopted");
    h.lifecycle.stop();
}

/// runs a slow periodic pass that collects what no trigger would (a deleted profile's leftovers)
#[rt::test(paused)]
async fn runs_a_slow_periodic_pass() {
    let leases: Rc<Leases> = Rc::default();
    let h = setup_with(&[&Rc::new(FakePreparer::of(CLAUDE))], collecting(&leases)).await;
    h.lifecycle.attach(&h.service.events);
    h.lifecycle.start().await.unwrap();
    let profile = h.create("Dev").await;
    let v1 = claude_ready(&h.lifecycle, &profile.id).await.prepared_dir;
    h.lifecycle.gc().await;
    leases.add(&v1);
    h.remove(&profile).await;
    gone(&h.root(), pointer(&v1)).await;
    h.lifecycle.gc().await;
    assert!(exists(&v1).await, "leased at the delete");

    leases.set.borrow_mut().clear();
    rt::time::advance(SESSION_PROFILE_GC_INTERVAL_MS as u64 - 1).await;
    assert!(exists(&v1).await, "not before the interval");
    let profile_dir = join(&[&h.root(), &profile.id]);
    let collected = gone(&h.root(), profile_dir.clone());
    rt::time::advance(1).await;
    collected.await;
    assert!(!exists(&profile_dir).await);
    h.lifecycle.stop();
}

/// on delete removes pointers and unleased versions; a leased one stays until a later GC
#[rt::test]
async fn on_delete_removes_pointers_and_unleased_versions() {
    let leases: Rc<Leases> = Rc::default();
    let codex = Rc::new(FakePreparer { per_account: true, ..FakePreparer::of(CODEX) });
    let h = setup_with(&[&codex], collecting(&leases)).await;
    h.lifecycle.attach(&h.service.events);
    let profile = h.create("Dev").await;
    let one = launch(&h.lifecycle, &profile.id, CODEX, Some("acc-1")).await.unwrap().prepared_dir;
    let two = launch(&h.lifecycle, &profile.id, CODEX, Some("acc-2")).await.unwrap().prepared_dir;
    h.lifecycle.gc().await;
    leases.add(&one);

    h.remove(&profile).await;
    let pointers = [pointer(&one), pointer(&two)];
    file_state(&h.root(), async move || !exists(&pointers[0]).await && !exists(&pointers[1]).await).await;
    h.lifecycle.gc().await;
    assert!(code(launch(&h.lifecycle, &profile.id, CODEX, Some("acc-1")).await).starts_with("PROFILE_NOT_FOUND"));
    assert!(!exists(&pointer(&one)).await);
    assert!(exists(&one).await, "the leased version survives the delete");
    assert!(!exists(&dirname(&two)).await, "the unleased key is gone");

    leases.set.borrow_mut().clear();
    h.lifecycle.gc().await;
    // The delete's own pass may still be the one removing the emptied parents.
    gone(&h.root(), join(&[&h.root(), &profile.id])).await;

    // After a restart the deleted profile still answers PROFILE_NOT_FOUND.
    let rebooted = h.make_with(&[&codex]);
    rebooted.start().await.unwrap();
    assert!(code(launch(&rebooted, &profile.id, CODEX, Some("acc-1")).await).starts_with("PROFILE_NOT_FOUND"));
    rebooted.gc().await;
}

/// flips the pointer atomically: a reader always sees a complete version
#[rt::test]
async fn flips_the_pointer_atomically() {
    let claude = Rc::new(FakePreparer::of(CLAUDE));
    let h = setup(&[&claude]).await;
    let profile = h.create("Dev").await;
    let key_dir = dirname(&claude_ready(&h.lifecycle, &profile.id).await.prepared_dir);
    let done = Rc::new(Cell::new(false));
    let (finished, id) = (done.clone(), profile.id.clone());
    let reader = rt::spawn(async move {
        let mut reads = 0;
        while !finished.get() {
            let version = read_current_version(&key_dir).await.expect("the pointer is never missing");
            let expected = ExpectedPreparedManifest { profile_id: &id, revision: "1" };
            read_prepared_manifest::<ClaudePreparedSection>(&join(&[&key_dir, &version]), expected).await.unwrap();
            reads += 1;
            rt::promise::tick().await;
        }
        reads
    });
    for _ in 0..10 {
        h.lifecycle.mark_stale(&profile.id, CLAUDE, None);
        claude_ready(&h.lifecycle, &profile.id).await;
    }
    done.set(true);
    assert!(reader.await > 0);
    assert_eq!(claude.calls(), 11);
}

/// treats a legacy unversioned key dir as stale and collects it subject to its lease
#[rt::test]
async fn collects_a_legacy_unversioned_key_dir_subject_to_its_lease() {
    let leases: Rc<Leases> = Rc::default();
    let h = setup_with(&[&Rc::new(FakePreparer::of(CLAUDE))], collecting(&leases)).await;
    let profile = h.create("Dev").await;
    let key_dir = h.key_dir(&profile, "claude", "shared");
    let skill = join(&[&key_dir, "skills", "a", "SKILL.md"]);
    fs::mkdir(&dirname(&skill), MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&skill, "legacy").await.unwrap();
    let manifest = json!({
        "schema": 1, "profileId": profile.id, "revision": "1", "agent": "claude", "accountKey": "shared", "preparedAt": "x", "agentSection": {},
    });
    let manifest_file = join(&[&key_dir, "manifest.json"]);
    fs::write_file(&manifest_file, json::stringify(&manifest)).await.unwrap();
    let stale = join(&[&key_dir, ".current.json.stale.tmp"]);
    fs::write_file(&stale, "half").await.unwrap();
    leases.add(&key_dir); // a chat launched before versioning runs in it

    let preparer = Rc::new(FakePreparer::of(CLAUDE));
    let booted = h.make_with(&[&preparer]);
    booted.start().await.unwrap();
    claude_ready(&booted, &profile.id).await;
    booted.gc().await;
    assert_eq!(preparer.calls(), 1, "the legacy dir is not a current version");
    let ready = claude_ready(&booted, &profile.id).await.prepared_dir;
    assert_eq!(dirname(&ready), key_dir);
    assert!(exists(&manifest_file).await, "leased legacy content is kept");
    assert!(exists(&skill).await);
    assert!(!exists(&stale).await);

    leases.set.borrow_mut().clear();
    booted.gc().await;
    assert_eq!(sorted_entries(&key_dir).await, ["current.json", &rt::path::basename(&ready)]);
}
