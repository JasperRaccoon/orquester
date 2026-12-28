//! Port of apps/daemon/src/agent-chat/supervisor.generations.test.ts
//!
//! Host updates, the daemon side: the multi-generation supervisor against fake hosts, one per generation, each in
//! its own fake tmux session, with the paused clock driving every timer. No process is ever spawned.
use super::*;
use crate::agent_chat::host_directory::{HostDirectory, HostRole};
use crate::agent_chat::host_registry::write_host_registry;
use async_trait::async_trait;
use orq_agent_host_support_1::agent_host::host_protocol::{
    AGENT_HOST_ENV, AGENT_HOST_PROTOCOL_VERSION, AGENT_HOST_RETIRE_MAX_MS, AGENT_HOST_UPDATE_GRACE_MS, AgentHostCapabilities,
    agent_host_service_session,
};
use orq_config_3::config_pkg::{
    AgentHostRegistryEntry, AgentHostRole, agent_host_foreign_threads_path, agent_host_registry_path, agent_host_socket_path,
    agent_host_token_path,
};
use rt::console::Logger;
use rt::date::iso;
use rt::process::{SIGKILL, SIGTERM, Signal};
use rt::testing::{TempDir, temp_dir};
use rt::time::now_ms;
use rt::{Error, fs, json};
use serde_json::{Map, Value};
use std::cell::OnceCell;
use std::collections::BTreeMap;

const FULL: AgentHostCapabilities =
    AgentHostCapabilities { session_profiles: None, cross_agent_fork: None, continuation_revival: Some(1), retire: Some(1), boxes: None };
fn old_code() -> String {
    "a".repeat(40)
}
fn new_code() -> String {
    "b".repeat(40)
}
fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

#[derive(Clone)]
struct FakeHost {
    generation: i64,
    instance: String,
    /// Its process runs.
    alive: bool,
    /// …and answers `/health` (a busy or wedged host does not).
    answers: bool,
    protocol_version: i64,
    code_stamp: String,
    /// Threads with a running turn.
    active: Vec<String>,
    retiring: bool,
    /// What it owns while retiring.
    owned: Vec<String>,
    capabilities: AgentHostCapabilities,
}
impl FakeHost {
    fn health(&self) -> AgentHostHealthResponse {
        AgentHostHealthResponse {
            ok: true,
            protocol_version: self.protocol_version,
            host_instance_id: self.instance.clone(),
            active_turn_thread_ids: self.active.clone(),
            background_work_thread_ids: Some(vec![]),
            pending_wakes: Some(vec![]),
            pid: 1000 + self.generation,
            started_at: "2026-11-01T00:00:00.000Z".into(),
            code_stamp: Some(Some(self.code_stamp.clone())),
            capabilities: Some(self.capabilities),
            generation: Some(self.generation),
            retiring: Some(self.retiring),
            owned_thread_ids: self.retiring.then(|| self.owned.clone()),
            ..AgentHostHealthResponse::default()
        }
    }
}
/// A current, idle host.
fn fake_host(generation: i64) -> FakeHost {
    FakeHost {
        generation,
        instance: format!("host-g{generation}"),
        alive: true,
        answers: true,
        protocol_version: AGENT_HOST_PROTOCOL_VERSION,
        code_stamp: new_code(),
        active: vec![],
        retiring: false,
        owned: vec![],
        capabilities: FULL,
    }
}
/// A previous version's host, retiring with `thread` still working on it.
fn retiring_host(generation: i64, thread: &str) -> FakeHost {
    FakeHost { code_stamp: old_code(), retiring: true, owned: ids(&[thread]), active: ids(&[thread]), ..fake_host(generation) }
}

struct Spawn {
    generation: i64,
    env: IndexMap<String, String>,
    foreign: Option<Vec<String>>,
}

type AdoptAnswer = LocalBoxFuture<'static, rt::Result<AdoptOutcome>>;

struct Harness {
    dir: TempDir,
    supervisor: OnceCell<Rc<AgentHostSupervisor>>,
    hosts: RefCell<BTreeMap<i64, FakeHost>>,
    sessions: RefCell<IndexSet<String>>,
    spawns: RefCell<Vec<Spawn>>,
    stops: RefCell<Vec<i64>>,
    retires: RefCell<Vec<i64>>,
    unretires: RefCell<Vec<i64>>,
    adoptions: RefCell<Vec<(i64, String)>>,
    /// What an adopt answers; absent = adopted at once.
    adopt_hook: RefCell<Option<Rc<dyn Fn(&str) -> AdoptAnswer>>>,
    /// Whether a spawned host comes up.
    spawn_ready: Cell<bool>,
    /// `tmux has-session` fails (tmux cannot tell).
    tmux_broken: Cell<bool>,
    /// No-tmux harness: the signals each direct child got, and whether it dies of them.
    signals: RefCell<Vec<(i64, Signal)>>,
    direct_dies: Cell<bool>,
    /// Runs inside `/retire` before the fake answers; may fail.
    before_retire: RefCell<Option<Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<()>>>>>,
    unretire_fails: Cell<bool>,
    /// Awaited by the spawn of a new tmux session, after `spawn_started`.
    spawn_gate: RefCell<Option<Promise<()>>>,
    spawn_started: Deferred<()>,
}

impl Harness {
    fn sup(&self) -> &Rc<AgentHostSupervisor> {
        self.supervisor.get().unwrap()
    }
    async fn init(&self) {
        self.sup().init(SupervisorInitOptions::default()).await.unwrap();
    }
    /// Advance the clock and fire due timers, then let the supervisor's queue drain.
    async fn pass_time(&self, ms: i64) {
        rt::time::advance(ms as u64).await;
        // Queued behind whatever the timers started; a current, healthy primary does nothing more.
        self.sup().check_health().await.unwrap();
    }
    /// The host at `generation`, when its process runs and answers.
    fn live(&self, generation: i64) -> Option<FakeHost> {
        self.hosts.borrow().get(&generation).filter(|host| host.alive && host.answers).cloned()
    }
    fn host(&self, generation: i64, change: impl FnOnce(&mut FakeHost)) {
        if let Some(host) = self.hosts.borrow_mut().get_mut(&generation) {
            change(host);
        }
    }
    /// The process and the session of `generation` end.
    fn die(&self, generation: i64) {
        self.host(generation, |host| host.alive = false);
        self.sessions.borrow_mut().shift_remove(&agent_host_service_session(generation));
    }
    /// Every chat of `generation` is idle, and released.
    fn release_all(&self, generation: i64) {
        self.host(generation, |host| {
            host.owned.clear();
            host.active.clear();
        });
    }
    /// A spawned host's process runs; it answers only when `spawn_ready`.
    fn spawned(&self, generation: i64, foreign: Option<Vec<String>>, env: IndexMap<String, String>) {
        self.spawns.borrow_mut().push(Spawn { generation, env, foreign });
        let instance = format!("host-g{generation}-spawn{}", self.spawns.borrow().len());
        self.hosts.borrow_mut().insert(generation, FakeHost { instance, answers: self.spawn_ready.get(), ..fake_host(generation) });
    }
    fn spawn_list(&self) -> Vec<(i64, Option<Vec<String>>)> {
        self.spawns.borrow().iter().map(|spawn| (spawn.generation, spawn.foreign.clone())).collect()
    }
    fn has_session(&self, generation: i64) -> bool {
        self.sessions.borrow().contains(&agent_host_service_session(generation))
    }
    fn adopted(&self) -> Vec<(i64, String)> {
        let mut adoptions = self.adoptions.borrow().clone();
        adoptions.sort();
        adoptions
    }
    fn on_adopt(&self, hook: impl Fn(&str) -> AdoptAnswer + 'static) {
        *self.adopt_hook.borrow_mut() = Some(Rc::new(hook));
    }
    fn primary(&self) -> Option<i64> {
        self.sup().primary().map(|host| host.generation)
    }
    async fn routed(&self, thread_id: &str) -> Option<i64> {
        self.sup().host_for_thread(thread_id).await.unwrap().map(|host| host.generation)
    }
    /// Every host the directory lists: its generation and whether it is the primary.
    fn listed(&self) -> Vec<(i64, bool)> {
        self.sup().hosts().iter().map(|host| (host.generation, host.role == HostRole::Primary)).collect()
    }
    fn registry_path(&self) -> String {
        agent_host_registry_path(&self.dir)
    }
    fn token_path(&self, generation: i64) -> String {
        agent_host_token_path(&self.dir, generation)
    }
    async fn registry(&self) -> Option<Vec<AgentHostRegistryEntry>> {
        let file = json::parse(&fs::read_file_to_string(&self.registry_path()).await.ok()?).unwrap();
        Some(json::from_value(file["hosts"].clone()).unwrap())
    }
    async fn recorded(&self) -> Vec<(i64, AgentHostRole)> {
        self.registry().await.unwrap().iter().map(|entry| (entry.generation, entry.role)).collect()
    }
    async fn pending_adoptions(&self) -> Vec<String> {
        let file = json::parse(&fs::read_file_to_string(&self.registry_path()).await.unwrap()).unwrap();
        file.get("pendingAdoptions").map(|ids| json::from_value(ids.clone()).unwrap()).unwrap_or_default()
    }
    /// A host left running by a previous daemon: its session, its token file.
    fn seed(&self, host: FakeHost) {
        let generation = host.generation;
        self.hosts.borrow_mut().insert(generation, host);
        self.sessions.borrow_mut().insert(agent_host_service_session(generation));
        let path = self.token_path(generation);
        fs::sync::mkdir(&rt::path::dirname(&path), fs::MkdirOptions::RECURSIVE).unwrap();
        fs::sync::write_file(&path, format!("tok-{generation}\n")).unwrap();
    }
    async fn seed_registry(&self, entries: Vec<AgentHostRegistryEntry>, pending_adoptions: &[&str]) {
        let registry = HostRegistryFile { entries, pending_adoptions: Some(ids(pending_adoptions)), ..HostRegistryFile::default() };
        write_host_registry(&self.registry_path(), &registry).await.unwrap();
    }
    /// Generation 0, stale and running a turn in each of `threads`: what a deploy finds.
    fn stale_busy_primary(&self, threads: &[&str]) {
        self.seed(FakeHost { code_stamp: old_code(), active: ids(threads), ..fake_host(0) });
    }
    /// Nothing is scheduled any more; what is on its way lands before the directory goes.
    async fn cleanup(&self) {
        self.sup().stop();
        settle().await;
    }
}

async fn settle() {
    for _ in 0..8 {
        rt::promise::tick().await;
    }
}
async fn exists(path: &str) -> bool {
    fs::stat(path).await.is_ok()
}
fn entry(generation: i64, role: AgentHostRole) -> AgentHostRegistryEntry {
    AgentHostRegistryEntry { generation, role, retiring_since: None, owned_thread_ids: None, extra: Map::new(), key_order: Default::default() }
}
fn retiring_entry(generation: i64, since: i64, owned: &[&str]) -> AgentHostRegistryEntry {
    AgentHostRegistryEntry {
        retiring_since: Some(Some(iso(since))),
        owned_thread_ids: Some(ids(owned)),
        ..entry(generation, AgentHostRole::Retiring)
    }
}

struct FakeTmux(Weak<Harness>);
#[async_trait(?Send)]
impl SupervisorTmux for FakeTmux {
    async fn has_service_session(&self, name: &str) -> rt::Result<bool> {
        let h = self.0.upgrade().unwrap();
        if h.tmux_broken.get() {
            return Err(Error::new("tmux has-session failed (1): lost server"));
        }
        Ok(h.sessions.borrow().contains(name))
    }
    async fn list_service_sessions(&self, prefix: &str) -> rt::Result<Vec<String>> {
        let h = self.0.upgrade().unwrap();
        Ok(h.sessions.borrow().iter().filter(|name| name.starts_with(prefix)).cloned().collect())
    }
    async fn kill_service_session(&self, name: &str) -> rt::Result<()> {
        let h = self.0.upgrade().unwrap();
        let suffix = name.strip_prefix(&format!("{}-", agent_host_service_session(0))).map(|generation| generation.parse().unwrap());
        h.die(suffix.unwrap_or(0));
        Ok(())
    }
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> rt::Result<()> {
        let h = self.0.upgrade().unwrap();
        let generation = opts.env[AGENT_HOST_ENV.generation].parse().unwrap();
        let foreign = match opts.env.get(AGENT_HOST_ENV.foreign_threads) {
            Some(path) => {
                let file: Value = json::parse(&fs::read_file_to_string(path).await?)?;
                Some(json::from_value(file["threadIds"].clone())?)
            }
            None => None,
        };
        h.spawn_started.resolve(());
        let gate = h.spawn_gate.borrow().clone();
        if let Some(gate) = gate {
            gate.await;
        }
        h.sessions.borrow_mut().insert(opts.name);
        h.spawned(generation, foreign, opts.env);
        Ok(())
    }
}

struct FakeChild(Weak<Harness>, i64);
impl DirectHostHandle for FakeChild {
    fn kill(&self, signal: Option<Signal>) {
        let h = self.0.upgrade().unwrap();
        h.signals.borrow_mut().push((self.1, signal.unwrap_or(SIGTERM)));
        if h.direct_dies.get() {
            h.host(self.1, |host| host.alive = false);
        }
    }
    fn pid(&self) -> Option<i64> {
        Some(2000 + self.1)
    }
    fn is_alive(&self) -> Option<bool> {
        Some(self.0.upgrade().unwrap().hosts.borrow()[&self.1].alive)
    }
}

struct Quiet;
impl Logger for Quiet {}

fn make_harness(direct: bool) -> Rc<Harness> {
    rt::time::mock_now(1_000_000);
    let h = Rc::new(Harness {
        dir: temp_dir("orq-host-gens-"),
        supervisor: OnceCell::new(),
        hosts: RefCell::default(),
        sessions: RefCell::default(),
        spawns: RefCell::default(),
        stops: RefCell::default(),
        retires: RefCell::default(),
        unretires: RefCell::default(),
        adoptions: RefCell::default(),
        adopt_hook: RefCell::default(),
        spawn_ready: Cell::new(true),
        tmux_broken: Cell::new(false),
        signals: RefCell::default(),
        direct_dies: Cell::new(true),
        before_retire: RefCell::default(),
        unretire_fails: Cell::new(false),
        spawn_gate: RefCell::default(),
        spawn_started: Deferred::new(),
    });
    let weak = Rc::downgrade(&h);
    let fake = move || weak.upgrade().unwrap();
    let unavailable = || Error::new("agent host unavailable");
    let tmux: Option<Rc<dyn SupervisorTmux>> = (!direct).then(|| Rc::new(FakeTmux(Rc::downgrade(&h))) as _);
    let mut adapters = SupervisorAdapters::new(
        Rc::new({
            let fake = fake.clone();
            move |generation| {
                let live = fake().live(generation);
                Box::pin(async move { live.map_or(ProbeOutcome::Unreachable, |host| ProbeOutcome::Healthy { health: host.health() }) })
            }
        }),
        Rc::new({
            let fake = fake.clone();
            move |generation| {
                let h = fake();
                h.stops.borrow_mut().push(generation);
                h.die(generation);
                Box::pin(async { Ok(()) })
            }
        }),
        tmux,
        Rc::new({
            let fake = fake.clone();
            move |_, _, env| {
                let h = fake();
                assert!(direct, "this harness runs under tmux");
                let generation = env[AGENT_HOST_ENV.generation].parse().unwrap();
                h.spawned(generation, None, env.clone());
                Ok(Rc::new(FakeChild(Rc::downgrade(&h), generation)))
            }
        }),
    );
    adapters.request_retire = Some(Rc::new({
        let fake = fake.clone();
        move |generation| {
            let h = fake();
            Box::pin(async move {
                h.retires.borrow_mut().push(generation);
                let host = h.live(generation).ok_or_else(unavailable)?;
                h.host(generation, |host| {
                    host.retiring = true;
                    host.owned = host.active.clone();
                });
                let before = h.before_retire.borrow().clone();
                if let Some(before) = before {
                    before().await?;
                }
                Ok(Some(host.active))
            })
        }
    }));
    adapters.request_unretire = Some(Rc::new({
        let fake = fake.clone();
        move |generation| {
            let h = fake();
            Box::pin(async move {
                h.unretires.borrow_mut().push(generation);
                h.live(generation).filter(|_| !h.unretire_fails.get()).ok_or_else(unavailable)?;
                h.host(generation, |host| {
                    host.retiring = false;
                    host.owned.clear();
                });
                Ok(())
            })
        }
    }));
    adapters.request_adopt = Some(Rc::new(move |generation, thread_id| {
        let h = fake();
        h.adoptions.borrow_mut().push((generation, thread_id.clone()));
        let hook = h.adopt_hook.borrow().clone();
        match hook {
            Some(hook) => hook(&thread_id),
            None => Box::pin(async { Ok(AdoptOutcome::Adopted) }),
        }
    }));
    adapters.sleep = Rc::new(|ms| Box::pin(rt::time::advance(ms as u64)));
    adapters.logger = Some(Rc::new(Quiet));
    let supervisor = AgentHostSupervisor::new(SupervisorOptions {
        appdir: h.dir.path().to_owned(),
        token_path: h.token_path(0),
        cwd: h.dir.path().to_owned(),
        env: IndexMap::new(),
        node_bin: "/usr/bin/node".into(),
        adapters,
        code_stamp: Some(new_code()),
        pending_wake_cap_ms: None,
        platform: Some("linux".into()),
        create_client: None,
    });
    h.supervisor.set(supervisor).ok().unwrap();
    h
}

fn pairs(list: &[(i64, &str)]) -> Vec<(i64, String)> {
    list.iter().map(|(generation, thread)| (*generation, (*thread).to_owned())).collect()
}

/// "update flow: a busy stale primary retires, keeping its working chats, while the next generation serves the rest"
#[rt::test(paused)]
async fn a_busy_stale_primary_retires_keeping_its_working_chats_while_the_next_generation_serves_the_rest() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    h.init().await;

    assert_eq!(*h.retires.borrow(), [0]);
    assert!(h.stops.borrow().is_empty(), "nothing is interrupted");
    assert_eq!(h.spawn_list(), [(1, Some(ids(&["t-busy"])))], "I3: the new host never touches what the old one keeps");
    {
        let spawns = h.spawns.borrow();
        assert_eq!(spawns[0].env[AGENT_HOST_ENV.token_path], h.token_path(1));
        assert!(spawns[0].env.contains_key(AGENT_HOST_ENV.socket));
    }
    assert!(h.has_session(0), "the old host keeps running");

    assert_eq!(h.primary(), Some(1));
    assert_eq!(h.listed(), [(1, true), (0, false)]);
    assert_eq!(h.routed("t-busy").await, Some(0));
    assert_eq!(h.routed("t-other").await, Some(1));
    let status = h.sup().restart_status();
    assert_eq!(status.pending_restart, None, "the update is applied: no restart pending");
    let retiring = status.retiring_hosts.unwrap();
    assert_eq!(retiring.len(), 1);
    assert_eq!(retiring[0].generation, 0);
    assert_eq!(retiring[0].threads.iter().map(|thread| thread.thread_id.as_str()).collect::<Vec<_>>(), ["t-busy"]);
    assert_eq!(h.sup().host_tokens().len(), 2, "both hosts may call the daemon back");
    let recorded: Vec<_> = h.registry().await.unwrap().into_iter().map(|e| (e.generation, e.role, e.owned_thread_ids)).collect();
    assert_eq!(recorded, [(0, AgentHostRole::Retiring, Some(ids(&["t-busy"]))), (1, AgentHostRole::Primary, None)]);
    h.cleanup().await;
}

/// "update flow, updateAfterBoot: init returns with the stale primary serving; the busy-chat update follows"
#[rt::test(paused)]
async fn update_after_boot_init_returns_with_the_stale_primary_serving_the_busy_chat_update_follows() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    h.sup().init(SupervisorInitOptions { update_after_boot: true }).await.unwrap();
    assert!(h.retires.borrow().is_empty(), "nothing retired inside the boot");
    assert!(h.spawns.borrow().is_empty(), "no replacement started inside the boot");
    assert_eq!(h.primary(), Some(0), "the old host serves meanwhile");
    assert_eq!(h.routed("t-other").await, Some(0));

    // The health tick is queued behind the update, so it returns once the update is done.
    h.sup().check_health().await.unwrap();
    assert_eq!(*h.retires.borrow(), [0]);
    assert!(h.stops.borrow().is_empty(), "nothing is interrupted");
    assert_eq!(h.primary(), Some(1));
    assert_eq!(h.routed("t-busy").await, Some(0));
    assert_eq!(h.routed("t-other").await, Some(1));
    h.cleanup().await;
}

/// "update flow: a replacement that never becomes ready is killed, the old host unretired, the registry restored — then Phase 1"
#[rt::test(paused)]
async fn a_replacement_that_never_becomes_ready_is_killed_the_old_host_unretired_the_registry_restored_then_phase_1() {
    let h = make_harness(false);
    h.spawn_ready.set(false);
    h.stale_busy_primary(&["t-busy"]);
    h.init().await;

    assert_eq!(*h.retires.borrow(), [0]);
    assert_eq!(*h.unretires.borrow(), [0]);
    assert!(!h.has_session(1), "the failed replacement is killed");
    assert!(!exists(&h.token_path(1)).await);
    assert_eq!(h.primary(), Some(0), "the old host serves everything again");
    assert_eq!(h.recorded().await, [(0, AgentHostRole::Primary)]);
    let pending = h.sup().restart_status().pending_restart.expect("the Phase 1 fallback: a restart is pending");
    assert!(pending.restarts_at.flatten().is_some(), "…bounded by the update grace");

    // Not retried on every evaluation: the grace restarts it through /stop.
    h.spawn_ready.set(true);
    h.pass_time(AGENT_HOST_UPDATE_GRACE_MS).await;
    assert_eq!(*h.retires.borrow(), [0]);
    assert_eq!(*h.stops.borrow(), [0]);
    assert_eq!(h.sup().status().state, AgentHostState::Healthy);
    h.cleanup().await;
}

/// An adopt the fake host answers only when told to; each request is noted in `order`.
fn adopt_on_demand(h: &Harness, order: &Rc<RefCell<Vec<String>>>) -> Rc<RefCell<Option<Deferred<rt::Result<AdoptOutcome>>>>> {
    let answer: Rc<RefCell<Option<Deferred<rt::Result<AdoptOutcome>>>>> = Rc::default();
    let (asked, order) = (answer.clone(), order.clone());
    h.on_adopt(move |thread_id| {
        order.borrow_mut().push(format!("adopt {thread_id}"));
        let answer = Deferred::new();
        let promise = answer.promise();
        *asked.borrow_mut() = Some(answer);
        Box::pin(promise)
    });
    answer
}

/// "release → adopt: a thread the retiring host releases is adopted by the primary before any request reaches it there"
#[rt::test(paused)]
async fn a_thread_the_retiring_host_releases_is_adopted_by_the_primary_before_any_request_reaches_it_there() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-a", "t-b"]);
    h.init().await;
    let order = Rc::new(RefCell::new(Vec::new()));
    let answer = adopt_on_demand(&h, &order);

    h.host(0, |host| host.owned = ids(&["t-b"]));
    h.pass_time(RETIRING_HOST_POLL_MS).await;
    assert_eq!(h.adopted(), pairs(&[(1, "t-a")]), "adopted on the primary");
    let (supervisor, noted) = (h.sup().clone(), order.clone());
    let routed = rt::spawn(async move {
        let host = supervisor.host_for_thread("t-a").await.unwrap().map(|host| host.generation);
        noted.borrow_mut().push(format!("routed to {host:?}"));
        host
    });
    order.borrow_mut().push("adopted t-a".into());
    let asked = answer.borrow_mut().take().unwrap();
    asked.resolve(Ok(AdoptOutcome::Adopted));
    assert_eq!(routed.await, Some(1));
    assert_eq!(*order.borrow(), ["adopt t-a", "adopted t-a", "routed to Some(1)"], "I2: adopted before the primary gets the thread");
    assert_eq!(h.routed("t-b").await, Some(0), "what it still owns stays there");
    let registry = h.registry().await.unwrap();
    assert_eq!(registry.iter().find(|entry| entry.generation == 0).unwrap().owned_thread_ids, Some(ids(&["t-b"])));
    h.cleanup().await;
}

/// The first `failures` adopts fail, the rest land.
fn failing_adopts(h: &Harness, failures: usize) -> Rc<Cell<usize>> {
    let left = Rc::new(Cell::new(failures));
    let counted = left.clone();
    h.on_adopt(move |_| {
        let fails = counted.get() > 0;
        counted.set(counted.get().saturating_sub(1));
        Box::pin(async move { if fails { Err(Error::new("agent host answered 503 to the adopt")) } else { Ok(AdoptOutcome::Adopted) } })
    });
    left
}

/// "release → adopt: a failed adoption is retried with backoff, never dropped"
#[rt::test(paused)]
async fn a_failed_adoption_is_retried_with_backoff_never_dropped() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    h.init().await;
    failing_adopts(&h, 2);
    h.release_all(0);
    h.pass_time(RETIRING_HOST_POLL_MS).await;
    assert_eq!(h.adopted().len(), 1);
    h.pass_time(1_000).await;
    assert_eq!(h.adopted().len(), 2);
    h.pass_time(2_000).await;
    assert_eq!(h.adopted(), pairs(&[(1, "t-busy"), (1, "t-busy"), (1, "t-busy")]));
    assert_eq!(h.routed("t-busy").await, Some(1));
    h.cleanup().await;
}

#[rt::test(paused)]
async fn a_409_thread_not_owned_from_the_retiring_host_adopts_the_thread_before_the_caller_retries() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    h.init().await;
    // A 409 alone moves nothing while the retiring host still lists the thread as its own.
    h.sup().ownership_stale("t-busy", 0).await.unwrap();
    assert!(h.adopted().is_empty());
    assert_eq!(h.routed("t-busy").await, Some(0));
    // Released, but the poll has not seen it yet.
    h.host(0, |host| host.owned.clear());
    h.sup().ownership_stale("t-busy", 0).await.unwrap();
    assert_eq!(h.adopted(), pairs(&[(1, "t-busy")]));
    assert_eq!(h.routed("t-busy").await, Some(1));
    h.cleanup().await;
}

/// "exit: a retiring host that owns nothing is stopped, its session, socket, token and foreign file removed, and its record dropped"
#[rt::test(paused)]
async fn a_retiring_host_that_owns_nothing_is_stopped_its_files_removed_and_its_record_dropped() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    h.init().await;
    let (socket_path, foreign_path) = (agent_host_socket_path(&h.dir, "linux", 0), agent_host_foreign_threads_path(&h.dir, 0));
    fs::sync::write_file(&socket_path, "").unwrap();
    fs::sync::write_file(&foreign_path, "{}").unwrap();
    h.release_all(0);
    h.pass_time(RETIRING_HOST_POLL_MS).await;

    assert_eq!(*h.stops.borrow(), [0]);
    assert!(!h.has_session(0));
    for path in [socket_path, h.token_path(0), foreign_path] {
        assert!(!exists(&path).await, "{path}");
    }
    assert_eq!(h.adopted(), pairs(&[(1, "t-busy")]), "its last thread was released, then adopted");
    assert_eq!(h.listed(), [(1, true)]);
    assert_eq!(h.recorded().await, [(1, AgentHostRole::Primary)]);
    h.cleanup().await;
}

/// "supervision: a retiring host that dies has its last-known threads adopted by the primary"
#[rt::test(paused)]
async fn a_retiring_host_that_dies_has_its_last_known_threads_adopted_by_the_primary() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-a", "t-b"]);
    h.init().await;
    h.die(0);
    h.pass_time(RETIRING_HOST_POLL_MS).await;

    assert!(h.stops.borrow().is_empty(), "a dead host is not asked to stop");
    assert_eq!(h.adopted(), pairs(&[(1, "t-a"), (1, "t-b")]));
    assert_eq!(h.listed(), [(1, true)]);
    assert_eq!(h.sup().protected_pids(), [1001]);
    h.cleanup().await;
}

/// "the cap: a host retiring for 12 h is stopped (its /stop marks what it cuts) and its threads adopted"
#[rt::test(paused)]
async fn the_cap_a_host_retiring_for_12_h_is_stopped_and_its_threads_adopted() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    h.init().await;
    let status = h.sup().restart_status().retiring_hosts.unwrap();
    assert_eq!(status[0].ends_at, Some(iso(now_ms() + AGENT_HOST_RETIRE_MAX_MS)));
    h.pass_time(AGENT_HOST_RETIRE_MAX_MS - RETIRING_HOST_POLL_MS).await;
    assert!(h.stops.borrow().is_empty());
    h.pass_time(RETIRING_HOST_POLL_MS).await;
    assert_eq!(*h.stops.borrow(), [0]);
    assert_eq!(h.adopted(), pairs(&[(1, "t-busy")]));
    assert_eq!(h.listed(), [(1, true)]);
    h.cleanup().await;
}

#[rt::test(paused)]
async fn restart_now_ends_every_retiring_host_and_leaves_a_current_primary_running() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    h.init().await;
    let instance = h.sup().restart_now().await.unwrap();
    assert_eq!(*h.stops.borrow(), [0]);
    assert_eq!(instance, Some(h.hosts.borrow()[&1].instance.clone()));
    assert_eq!(h.spawns.borrow().len(), 1);
    assert_eq!(h.adopted(), pairs(&[(1, "t-busy")]));
    h.cleanup().await;
}

#[rt::test(paused)]
async fn with_more_than_3_retiring_hosts_the_oldest_is_ended_through_the_cap_path_before_the_next_retires() {
    let h = make_harness(false);
    for (generation, thread) in [(0, "t-0"), (1, "t-1"), (2, "t-2")] {
        h.seed(retiring_host(generation, thread));
    }
    h.seed(FakeHost { code_stamp: old_code(), active: ids(&["t-3"]), ..fake_host(3) });
    let since = |hours_ago: i64| now_ms() - hours_ago * 3_600_000;
    let entries = vec![
        retiring_entry(0, since(3), &["t-0"]),
        retiring_entry(1, since(2), &["t-1"]),
        retiring_entry(2, since(1), &["t-2"]),
        entry(3, AgentHostRole::Primary),
    ];
    h.seed_registry(entries, &[]).await;
    h.init().await;

    assert_eq!(*h.stops.borrow(), [0], "the oldest retiring host is ended first");
    assert_eq!(h.adopted(), pairs(&[(3, "t-0")]), "…its chat adopted (by the primary of that moment)");
    assert_eq!(h.spawn_list(), [(4, Some(ids(&["t-1", "t-2", "t-3"])))]);
    assert_eq!(h.listed(), [(4, true), (3, false), (2, false), (1, false)]);
    h.cleanup().await;
}

/// "daemon restart: every recorded host is adopted in its role; threads released or owned by a gone host are adopted"
#[rt::test(paused)]
async fn daemon_restart_every_recorded_host_is_adopted_in_its_role_and_orphaned_threads_are_adopted() {
    let h = make_harness(false);
    h.seed(fake_host(1));
    h.seed(retiring_host(0, "t-a"));
    let entries = vec![
        // Released t-b while no daemon watched.
        AgentHostRegistryEntry {
            extra: Map::from_iter([("socket".to_owned(), "s".into())]),
            ..retiring_entry(0, now_ms() - 60_000, &["t-a", "t-b"])
        },
        entry(1, AgentHostRole::Primary),
        // Died while no daemon watched.
        retiring_entry(2, now_ms() - 60_000, &["t-c"]),
    ];
    h.seed_registry(entries, &[]).await;
    h.init().await;

    assert!(h.spawns.borrow().is_empty(), "the live primary is adopted, not respawned");
    assert_eq!(h.primary(), Some(1));
    assert_eq!(h.routed("t-a").await, Some(0));
    assert_eq!(h.adopted(), pairs(&[(1, "t-b"), (1, "t-c")]));
    assert_eq!(h.recorded().await, [(0, AgentHostRole::Retiring), (1, AgentHostRole::Primary)]);
    // A recorded host's entry is `{ ...kept, generation, ...fields, socket, … }`, `kept` without those fields.
    let written = rt::json::parse(&fs::read_file_to_string(&h.registry_path()).await.unwrap()).unwrap();
    let host = written["hosts"].as_array().unwrap().iter().find(|host| host["generation"] == 0).unwrap();
    let keys: Vec<&str> = host.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys.join(" "), "generation socket role retiringSince ownedThreadIds tokenPath tmuxSession");
    h.cleanup().await;
}

/// "daemon restart: a primary gone while a retiring host lives is respawned as a NEW generation that leaves its chats alone"
#[rt::test(paused)]
async fn daemon_restart_a_primary_gone_while_a_retiring_host_lives_is_respawned_as_a_new_generation() {
    let h = make_harness(false);
    h.seed(retiring_host(0, "t-a"));
    h.seed_registry(vec![retiring_entry(0, now_ms(), &["t-a"]), entry(1, AgentHostRole::Primary)], &[]).await;
    h.init().await;

    assert_eq!(h.spawn_list(), [(2, Some(ids(&["t-a"])))], "never a host that reconciles every thread");
    assert_eq!(h.primary(), Some(2));
    assert_eq!(h.routed("t-a").await, Some(0));
    h.cleanup().await;
}

#[rt::test(paused)]
async fn daemon_restart_a_host_that_came_up_mid_update_recorded_as_starting_is_the_primary() {
    let h = make_harness(false);
    h.seed(retiring_host(0, "t-a"));
    h.seed(fake_host(1));
    h.seed_registry(vec![retiring_entry(0, now_ms(), &["t-a"]), entry(1, AgentHostRole::Starting)], &[]).await;
    h.init().await;

    assert!(h.spawns.borrow().is_empty());
    assert_eq!(h.primary(), Some(1));
    assert_eq!(h.recorded().await, [(0, AgentHostRole::Retiring), (1, AgentHostRole::Primary)]);
    h.cleanup().await;
}

#[rt::test(paused)]
async fn daemon_restart_a_dead_mid_update_host_is_discarded_its_retiring_predecessor_keeps_its_chats_under_a_new_primary() {
    let h = make_harness(false);
    h.seed(retiring_host(0, "t-a"));
    h.seed_registry(vec![retiring_entry(0, now_ms(), &["t-a"]), entry(1, AgentHostRole::Starting)], &[]).await;
    fs::sync::write_file(&agent_host_foreign_threads_path(&h.dir, 1), "{}").unwrap();
    h.init().await;

    assert_eq!(h.spawn_list(), [(2, Some(ids(&["t-a"])))]);
    assert!(!exists(&agent_host_foreign_threads_path(&h.dir, 1)).await);
    h.cleanup().await;
}

#[rt::test(paused)]
async fn no_registry_the_single_host_boot_is_unchanged_and_writes_none() {
    let h = make_harness(false);
    h.seed(fake_host(0));
    h.init().await;
    assert_eq!(h.primary(), Some(0));
    assert!(h.spawns.borrow().is_empty());
    h.sup().restart_now().await.unwrap();
    assert_eq!(h.spawn_list(), [(0, None)], "in place, as before generations");
    assert_eq!(h.registry().await, None);
    h.cleanup().await;
}

#[rt::test(paused)]
async fn a_stale_busy_host_without_the_retire_capability_is_never_retired() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    h.host(0, |host| host.capabilities.retire = Some(0));
    h.init().await;
    assert!(h.retires.borrow().is_empty());
    assert!(h.spawns.borrow().is_empty());
    assert!(h.sup().restart_status().pending_restart.is_some());
    h.cleanup().await;
}

/// "update flow, no tmux: the old host is unretired only once the failed replacement is confirmed gone — SIGKILL after SIGTERM"
#[rt::test(paused)]
async fn no_tmux_the_old_host_is_unretired_only_once_the_failed_replacement_is_confirmed_gone() {
    let h = make_harness(true);
    h.spawn_ready.set(false);
    // A child that outlives both signals (its SIGTERM teardown would write the chats it took).
    h.direct_dies.set(false);
    h.stale_busy_primary(&["t-busy"]);
    h.init().await;

    assert_eq!(*h.signals.borrow(), [(1, SIGTERM), (1, SIGKILL)]);
    assert!(h.unretires.borrow().is_empty(), "I1: the old host takes nothing back while the new one may run");
    assert_eq!(h.sup().status().state, AgentHostState::Error);
    assert_eq!(h.primary(), None);
    assert_eq!(h.routed("t-busy").await, Some(0), "what the old host kept stays served");

    h.host(1, |host| host.alive = false);
    h.pass_time(30_000).await;
    assert_eq!(*h.unretires.borrow(), [0]);
    assert_eq!(h.primary(), Some(0));
    h.cleanup().await;
}

/// "update flow: a /retire that failed on a host that cannot be unretired restarts it (Phase 1), never leaving a retired primary"
#[rt::test(paused)]
async fn a_retire_that_failed_on_a_host_that_cannot_be_unretired_restarts_it_never_leaving_a_retired_primary() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    // The retire landed; its answer was lost.
    *h.before_retire.borrow_mut() = Some(Rc::new(|| Box::pin(async { Err(Error::new("socket hang up")) })));
    h.unretire_fails.set(true);
    h.init().await;

    assert!(h.unretires.borrow().len() > 1, "the unretire is retried");
    assert_eq!(*h.stops.borrow(), [0], "then the old host is stopped: its /stop marks what it kept for continuation");
    assert_eq!(h.spawns.borrow().iter().map(|spawn| spawn.generation).collect::<Vec<_>>(), [0]);
    assert_eq!(h.sup().status().state, AgentHostState::Healthy);
    assert!(!h.hosts.borrow()[&0].retiring, "the primary is the new, unretired host");
    h.cleanup().await;
}

/// "routing: a request for a chat the old host keeps goes there as soon as /retire answers, not after the switch"
#[rt::test(paused)]
async fn a_request_for_a_chat_the_old_host_keeps_goes_there_as_soon_as_retire_answers_not_after_the_switch() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    let (asked, answer, gate) = (Deferred::<()>::new(), Deferred::<()>::new(), Deferred::<()>::new());
    let (retire_asked, retire_answer) = (asked.clone(), answer.promise());
    *h.before_retire.borrow_mut() = Some(Rc::new(move || {
        retire_asked.resolve(());
        let answer = retire_answer.clone();
        Box::pin(async move {
            answer.await;
            Ok(())
        })
    }));
    *h.spawn_gate.borrow_mut() = Some(gate.promise());
    let booted = h.sup().init(SupervisorInitOptions::default());
    asked.promise().await;
    let supervisor = h.sup().clone();
    let routed = rt::spawn(async move { supervisor.host_for_thread("t-busy").await.unwrap().map(|host| host.generation) });
    assert_eq!(routed.peek(), None, "any thread may be one it keeps until /retire answers");
    answer.resolve(());
    h.spawn_started.promise().await;
    settle().await;
    assert_eq!(routed.peek(), Some(Some(0)), "served by the old host while the new one is still starting");
    gate.resolve(());
    booted.await.unwrap();
    h.cleanup().await;
}

/// "supervision: a silent retiring host whose death tmux cannot confirm keeps its chats until it can"
#[rt::test(paused)]
async fn a_silent_retiring_host_whose_death_tmux_cannot_confirm_keeps_its_chats_until_it_can() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    h.init().await;
    h.host(0, |host| host.answers = false);
    h.tmux_broken.set(true);

    h.pass_time(RETIRING_HOST_POLL_MS).await;
    assert!(h.adopted().is_empty(), "a tmux error is no death");
    h.pass_time(60_000).await;
    assert!(h.adopted().is_empty(), "silent for a minute: killed, but its exit cannot be confirmed, so nothing moves (I1)");
    assert_eq!(h.routed("t-busy").await, Some(0));
    assert!(h.sup().restart_status().retiring_hosts.unwrap()[0].stop_unconfirmed_since.is_some());

    h.tmux_broken.set(false);
    h.pass_time(30_000).await;
    assert_eq!(h.adopted(), pairs(&[(1, "t-busy")]));
    assert_eq!(h.listed(), [(1, true)]);
    h.cleanup().await;
}

/// "daemon restart: a retiring host that misses its first probe is kept — the poll's patience decides, not one timeout"
#[rt::test(paused)]
async fn daemon_restart_a_retiring_host_that_misses_its_first_probe_is_kept() {
    let h = make_harness(false);
    h.seed(fake_host(1));
    h.seed(FakeHost { answers: false, ..retiring_host(0, "t-a") });
    h.seed_registry(vec![retiring_entry(0, now_ms(), &["t-a"]), entry(1, AgentHostRole::Primary)], &[]).await;
    h.init().await;

    assert!(h.has_session(0), "not killed");
    assert!(h.adopted().is_empty());
    assert_eq!(h.routed("t-a").await, Some(0));
    h.host(0, |host| host.answers = true);
    h.pass_time(RETIRING_HOST_POLL_MS).await;
    assert_eq!(h.sup().restart_status().retiring_hosts.unwrap()[0].host_instance_id.as_deref(), Some("host-g0"));
    h.cleanup().await;
}

#[rt::test(paused)]
async fn daemon_restart_a_retiring_host_of_another_protocol_version_is_ended_through_the_cap_path_and_its_chats_adopted() {
    let h = make_harness(false);
    h.seed(fake_host(1));
    h.seed(FakeHost { protocol_version: AGENT_HOST_PROTOCOL_VERSION + 1, ..retiring_host(0, "t-a") });
    h.seed_registry(vec![retiring_entry(0, now_ms(), &["t-a"]), entry(1, AgentHostRole::Primary)], &[]).await;
    h.init().await;

    assert_eq!(*h.stops.borrow(), [0], "its /stop marks what it cuts for continuation");
    assert_eq!(h.adopted(), pairs(&[(1, "t-a")]));
    assert_eq!(h.listed(), [(1, true)]);
    h.cleanup().await;
}

#[rt::test(paused)]
async fn i5_a_released_chat_stays_in_the_registry_until_its_adoption_completes() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    h.init().await;
    let answer = adopt_on_demand(&h, &Rc::default());
    h.release_all(0);
    h.pass_time(RETIRING_HOST_POLL_MS).await;

    assert_eq!(h.pending_adoptions().await, ["t-busy"], "a daemon that dies now still adopts it at boot");
    let asked = answer.borrow_mut().take().unwrap();
    asked.resolve(Ok(AdoptOutcome::Adopted));
    h.routed("t-busy").await;
    assert!(h.pending_adoptions().await.is_empty());
    h.cleanup().await;
}

#[rt::test(paused)]
async fn daemon_restart_adoptions_the_previous_daemon_did_not_see_complete_are_adopted_at_boot() {
    let h = make_harness(false);
    h.seed(fake_host(1));
    h.seed_registry(vec![entry(1, AgentHostRole::Primary)], &["t-x"]).await;
    h.init().await;
    assert_eq!(h.adopted(), pairs(&[(1, "t-x")]));
    h.routed("t-x").await;
    assert!(h.pending_adoptions().await.is_empty());
    h.cleanup().await;
}

#[rt::test(paused)]
async fn a_chat_whose_adoption_keeps_failing_is_listed_on_the_status_page_until_it_lands_and_still_retried() {
    let h = make_harness(false);
    h.stale_busy_primary(&["t-busy"]);
    h.init().await;
    let failures = failing_adopts(&h, usize::MAX);
    h.release_all(0);
    let stuck = || h.sup().restart_status().stuck_adoptions.map(|stuck| stuck.into_iter().map(|s| s.thread_id).collect::<Vec<_>>());
    h.pass_time(RETIRING_HOST_POLL_MS).await;
    assert_eq!(stuck(), None, "one failure is not reported yet");
    for ms in [1_000, 2_000, 4_000, 8_000] {
        h.pass_time(ms).await;
    }
    assert_eq!(stuck(), Some(ids(&["t-busy"])));

    failures.set(0);
    h.pass_time(16_000).await;
    h.routed("t-busy").await;
    assert_eq!(stuck(), None);
    h.cleanup().await;
}

#[rt::test(paused)]
async fn daemon_restart_unreadable_registry_live_hosts_are_accounted_for_from_their_own_health_one_that_cannot_be_blocks_the_boot() {
    let h = make_harness(false);
    h.seed(fake_host(1));
    h.seed(retiring_host(0, "t-a"));
    h.seed(FakeHost { answers: false, ..fake_host(2) });
    fs::write_file(&h.registry_path(), "{ not json").await.unwrap();
    h.init().await;

    assert_eq!(h.sup().status().state, AgentHostState::Error, "generation 2 runs and cannot say what it owns");
    assert_eq!(h.primary(), None);
    assert!(h.spawns.borrow().is_empty(), "no host is started that would own its chats");

    h.die(2);
    h.pass_time(15_000).await;
    assert!(h.spawns.borrow().is_empty());
    assert_eq!(h.primary(), Some(1));
    assert_eq!(h.routed("t-a").await, Some(0), "the retiring host keeps its chat");
    h.cleanup().await;
}

#[rt::test(paused)]
async fn i1_i4_an_adoption_in_backoff_when_its_primary_retires_keeping_the_chat_never_reaches_the_new_primary() {
    let h = make_harness(false);
    // The previous daemon left t-busy's adoption pending; the stale, busy primary runs it now.
    h.stale_busy_primary(&["t-busy"]);
    h.seed_registry(vec![entry(0, AgentHostRole::Primary)], &["t-busy"]).await;
    failing_adopts(&h, 1);
    h.init().await;
    assert_eq!(h.primary(), Some(1), "the update retired generation 0, keeping t-busy");

    h.pass_time(1_000).await;
    h.pass_time(2_000).await;
    assert_eq!(h.adopted(), pairs(&[(0, "t-busy")]), "the retry is dropped: generation 0 still runs t-busy");
    assert!(h.pending_adoptions().await.is_empty());

    // Its release starts a fresh adoption.
    h.host(0, |host| host.owned.clear());
    h.pass_time(RETIRING_HOST_POLL_MS).await;
    assert_eq!(h.adopted(), pairs(&[(0, "t-busy"), (1, "t-busy")]));
    h.cleanup().await;
}

#[rt::test(paused)]
async fn daemon_restart_a_respawned_primary_boots_with_pending_adoptions_as_foreign_and_adopts_them() {
    let h = make_harness(false);
    h.seed_registry(vec![entry(0, AgentHostRole::Primary)], &["t-x"]).await;
    h.init().await;
    assert_eq!(h.spawn_list(), [(0, Some(ids(&["t-x"])))], "t-x reaches it through /adopt, not its boot reconcile");
    assert_eq!(h.adopted(), pairs(&[(0, "t-x")]));
    h.cleanup().await;
}
