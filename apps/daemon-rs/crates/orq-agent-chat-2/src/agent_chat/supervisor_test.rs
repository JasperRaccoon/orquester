//! Port of apps/daemon/src/agent-chat/supervisor.test.ts
//!
//! The boot-adoption state machine, against a fake host. No process is ever spawned: every side effect is injected, because this
//! package may not launch a daemon or a host at all.
use super::*;
use async_trait::async_trait;
use orq_agent_host_support_1::agent_host::host_protocol::{
    AGENT_HOST_CAPABILITIES, AGENT_HOST_PROTOCOL_VERSION, AGENT_HOST_SERVICE_SESSION, AGENT_HOST_UPDATE_GRACE_MS,
};
use rt::console::Logger;
use rt::date::iso;
use rt::process::Signal;
use rt::testing::{TempDir, temp_dir};
use rt::{Error, fs, json};
use serde_json::{Value, json};
use std::cell::OnceCell;
use std::collections::{HashMap, VecDeque};

/// The host's wire version the daemon is waiting to replace.
const STALE: i64 = AGENT_HOST_PROTOCOL_VERSION + 1;
const HOUR: i64 = 3_600_000;

type Held = rt::Result<Option<Vec<String>>>;

struct Harness {
    dir: TempDir,
    supervisor: OnceCell<Rc<AgentHostSupervisor>>,
    /// Queue of probe answers; the last one repeats.
    probes: RefCell<VecDeque<ProbeOutcome>>,
    /// Each spawn: whether a kill came first.
    spawns: RefCell<Vec<bool>>,
    stop_requests: Cell<usize>,
    token_path: String,
    /// The injected clock.
    clock: Cell<i64>,
    /// Makes the next spawn fail, as a real tmux failure does.
    spawn_throws: Cell<bool>,
    /// Overrides the queued probe answers.
    probe_hook: RefCell<Option<Rc<dyn Fn(&Harness) -> ProbeOutcome>>>,
    /// Ordered record of kills, spawns, session stops and hand-overs.
    order: RefCell<Vec<String>>,
    /// The token file's content at the moment the new session was created, and at the kill.
    token_at_spawn: RefCell<Option<String>>,
    token_at_kill: RefCell<Option<String>>,
    /// How many times `on_providers_revision` fired.
    provider_revisions: Cell<usize>,
    /// How many `has_service_session` polls after the stop request the fake host's PROCESS takes to exit (its tmux session ends with
    /// it). `None` = never.
    host_exits_after_polls: Cell<Option<usize>>,
    /// Whether the service session still existed at the moment it was killed.
    killed_session_was_alive: Cell<Option<bool>>,
    session_exists: Cell<bool>,
    killed_since_spawn: Cell<bool>,
    /// Agent goals: `POST /goals/hold` requests that reached the fake host.
    hold_requests: Cell<usize>,
    /// What the fake host answers a hold request; absent = holds nothing.
    hold_hook: RefCell<Option<Rc<dyn Fn() -> LocalBoxFuture<'static, Held>>>>,
    /// Legacy handover: what the fake host's snapshot says of a thread's running turn (absent = unreadable).
    legacy_turns: RefCell<HashMap<String, LegacyGoalTurn>>,
    /// What the daemon's own tab records name as each thread's adapter (absent = unknown).
    thread_adapters: RefCell<HashMap<String, String>>,
    /// Every thread whose session the supervisor stopped.
    session_stops: RefCell<Vec<String>>,
    session_stop_throws: Cell<bool>,
    /// Every `POST /goals/resume-sessions` body, and whether the fake host refuses it.
    resume_calls: RefCell<Vec<Vec<String>>>,
    resume_refused: Cell<bool>,
    /// Every line the supervisor logged.
    logs: RefCell<Vec<String>>,
}

impl Harness {
    fn sup(&self) -> &Rc<AgentHostSupervisor> {
        self.supervisor.get().unwrap()
    }
    fn now(&self) -> i64 {
        self.clock.get()
    }
    /// Advance the injected clock past a window.
    fn advance(&self, ms: i64) {
        self.clock.set(self.clock.get() + ms);
    }
    fn hook(&self, hook: impl Fn(&Harness) -> ProbeOutcome + 'static) {
        *self.probe_hook.borrow_mut() = Some(Rc::new(hook));
    }
    fn queue(&self, probe: ProbeOutcome) {
        *self.probes.borrow_mut() = [probe].into();
    }
    fn hold(&self, hook: impl Fn() -> LocalBoxFuture<'static, Held> + 'static) {
        *self.hold_hook.borrow_mut() = Some(Rc::new(hook));
    }
    fn turn(&self, thread_id: &str, turn: LegacyGoalTurn) {
        self.legacy_turns.borrow_mut().insert(thread_id.into(), turn);
    }
    async fn init(&self) {
        self.sup().init(SupervisorInitOptions::default()).await.unwrap();
    }
    async fn check(&self) {
        self.sup().check_health().await.unwrap();
    }
    fn spawned(&self) -> usize {
        self.spawns.borrow().len()
    }
    fn stops(&self) -> Vec<String> {
        self.session_stops.borrow().clone()
    }
    fn state(&self) -> AgentHostState {
        self.sup().status().state
    }
    fn pending(&self) -> bool {
        self.sup().status().pending_version_restart
    }
    fn instance(&self) -> Option<String> {
        self.sup().status().host_instance_id
    }
    fn logged(&self, part: &str) -> bool {
        self.logs.borrow().iter().any(|line| line.contains(part))
    }
    async fn token_file(&self) -> Option<String> {
        fs::read_file_to_string(&self.token_path).await.ok().map(|raw| raw.trim().to_owned())
    }
}

struct FakeTmux(Weak<Harness>);
#[async_trait(?Send)]
impl SupervisorTmux for FakeTmux {
    async fn has_service_session(&self, name: &str) -> rt::Result<bool> {
        let h = self.0.upgrade().unwrap();
        if name != AGENT_HOST_SERVICE_SESSION {
            return Ok(false);
        }
        // After a stop request the fake host takes N polls to exit, and its session ends with the process: the real teardown's shape.
        if h.session_exists.get() && h.stop_requests.get() > 0 {
            match h.host_exits_after_polls.get() {
                Some(0) => h.session_exists.set(false),
                Some(left) => h.host_exits_after_polls.set(Some(left - 1)),
                None => {}
            }
        }
        Ok(h.session_exists.get())
    }
    async fn list_service_sessions(&self, _prefix: &str) -> rt::Result<Vec<String>> {
        let exists = self.0.upgrade().unwrap().session_exists.get();
        Ok(exists.then(|| AGENT_HOST_SERVICE_SESSION.to_owned()).into_iter().collect())
    }
    async fn kill_service_session(&self, _name: &str) -> rt::Result<()> {
        let h = self.0.upgrade().unwrap();
        *h.token_at_kill.borrow_mut() = h.token_file().await;
        h.killed_session_was_alive.set(Some(h.session_exists.replace(false)));
        h.killed_since_spawn.set(true);
        h.order.borrow_mut().push("kill".into());
        Ok(())
    }
    async fn new_service_session(&self, _opts: NewServiceSessionOptions) -> rt::Result<()> {
        let h = self.0.upgrade().unwrap();
        if h.spawn_throws.get() {
            return Err(Error::new("duplicate session: orqsvc-agent-host"));
        }
        h.session_exists.set(true);
        *h.token_at_spawn.borrow_mut() = h.token_file().await;
        h.order.borrow_mut().push("spawn".into());
        h.spawns.borrow_mut().push(h.killed_since_spawn.replace(false));
        Ok(())
    }
}

struct FakeChild;
impl DirectHostHandle for FakeChild {
    fn kill(&self, _signal: Option<Signal>) {}
    fn pid(&self) -> Option<i64> {
        Some(9191)
    }
}

struct Lines(Weak<Harness>);
impl Lines {
    fn push(&self, line: &str) {
        if let Some(h) = self.0.upgrade() {
            h.logs.borrow_mut().push(line.to_owned());
        }
    }
}
impl Logger for Lines {
    fn log(&self, line: &str) {
        self.push(line);
    }
    fn warn(&self, line: &str) {
        self.push(line);
    }
    fn error(&self, line: &str) {
        self.push(line);
    }
}

#[derive(Default, PartialEq, Clone, Copy)]
enum Tmux {
    /// A tmux without our session.
    #[default]
    Empty,
    /// A tmux with our session, when a token is seeded.
    Running,
    None,
}

#[derive(Default)]
struct Opts {
    tmux: Tmux,
    seed_token: Option<&'static str>,
    spawn_throws: bool,
    code_stamp: Option<String>,
    /// The daemon's own liveness view.
    daemon_background: Option<Rc<dyn Fn() -> Option<Vec<String>>>>,
    /// The machine's load per CPU.
    load_per_cpu: Option<f64>,
    pending_wake_cap_ms: Option<i64>,
}

/// What a deploy finds: our session running, its token on disk.
fn deploy() -> Opts {
    Opts { tmux: Tmux::Running, seed_token: Some("tok"), ..Opts::default() }
}

/// A healthy host's answer, with the wire fields of `overrides`.
fn healthy(overrides: Value) -> ProbeOutcome {
    let mut health = json!({
        "ok": true,
        "protocolVersion": AGENT_HOST_PROTOCOL_VERSION,
        "hostInstanceId": "host-1",
        "liveThreadIds": [],
        "activeTurnThreadIds": [],
        "pid": 4242,
        "startedAt": "2026-09-21T00:00:00.000Z",
    });
    health.as_object_mut().unwrap().extend(overrides.as_object().unwrap().clone());
    ProbeOutcome::Healthy { health: json::from_value(health).unwrap() }
}
fn plain() -> ProbeOutcome {
    healthy(json!({}))
}
fn replacement() -> ProbeOutcome {
    healthy(json!({ "hostInstanceId": "host-2" }))
}

/// Reality for a version-mismatch restart: the old host keeps answering the mismatched version (it is the same process) until the
/// replacement is spawned, and the replacement answers the current version. A fixed queue cannot model that, because the supervisor
/// probes more than once.
fn mismatch_until_replaced(h: &Harness, active: &'static [&'static str]) {
    h.hook(move |h| match h.spawned() {
        0 => healthy(json!({ "protocolVersion": STALE, "activeTurnThreadIds": active })),
        _ => replacement(),
    });
}

fn make_harness(probes: Vec<ProbeOutcome>, opts: Opts) -> Rc<Harness> {
    let dir = temp_dir("orq-agent-host-");
    let token_path = dir.join("agent-host.token");
    if let Some(token) = opts.seed_token {
        dir.write("agent-host.token", format!("{token}\n"));
    }
    let h = Rc::new(Harness {
        dir,
        supervisor: OnceCell::new(),
        probes: RefCell::new(probes.into()),
        spawns: RefCell::default(),
        stop_requests: Cell::new(0),
        token_path: token_path.clone(),
        clock: Cell::new(1_000_000),
        spawn_throws: Cell::new(opts.spawn_throws),
        probe_hook: RefCell::default(),
        order: RefCell::default(),
        token_at_spawn: RefCell::default(),
        token_at_kill: RefCell::default(),
        provider_revisions: Cell::new(0),
        host_exits_after_polls: Cell::new(None),
        killed_session_was_alive: Cell::new(None),
        session_exists: Cell::new(opts.tmux == Tmux::Running && opts.seed_token.is_some()),
        killed_since_spawn: Cell::new(false),
        hold_requests: Cell::new(0),
        hold_hook: RefCell::default(),
        legacy_turns: RefCell::default(),
        thread_adapters: RefCell::default(),
        session_stops: RefCell::default(),
        session_stop_throws: Cell::new(false),
        resume_calls: RefCell::default(),
        resume_refused: Cell::new(false),
        logs: RefCell::default(),
    });
    let weak = Rc::downgrade(&h);
    let fake = move || weak.upgrade().unwrap();
    let tmux: Option<Rc<dyn SupervisorTmux>> = match opts.tmux {
        Tmux::None => None,
        _ => Some(Rc::new(FakeTmux(Rc::downgrade(&h)))),
    };
    let mut adapters = SupervisorAdapters::new(
        Rc::new({
            let fake = fake.clone();
            move |_| {
                let h = fake();
                Box::pin(async move {
                    let hook = h.probe_hook.borrow().clone();
                    if let Some(hook) = hook {
                        return hook(&h);
                    }
                    let mut probes = h.probes.borrow_mut();
                    if probes.len() > 1 { probes.pop_front().unwrap() } else { probes[0].clone() }
                })
            }
        }),
        Rc::new({
            let fake = fake.clone();
            move |_| {
                let h = fake();
                Box::pin(async move {
                    h.stop_requests.set(h.stop_requests.get() + 1);
                    Ok(())
                })
            }
        }),
        tmux,
        Rc::new({
            let fake = fake.clone();
            move |_, _, _| {
                let h = fake();
                if h.spawn_throws.get() {
                    return Err(Error::new("spawn failed"));
                }
                h.spawns.borrow_mut().push(h.killed_since_spawn.replace(false));
                Ok(Rc::new(FakeChild))
            }
        }),
    );
    adapters.on_providers_revision = Some(Rc::new({
        let fake = fake.clone();
        move || {
            let h = fake();
            h.provider_revisions.set(h.provider_revisions.get() + 1);
        }
    }));
    adapters.background_work_thread_ids = opts.daemon_background;
    adapters.load_per_cpu = opts.load_per_cpu.map(|load| Rc::new(move || load) as Rc<dyn Fn() -> f64>);
    adapters.logger = Some(Rc::new(Lines(Rc::downgrade(&h))));
    adapters.request_hold_goals = Some(Rc::new({
        let fake = fake.clone();
        move || {
            let h = fake();
            h.hold_requests.set(h.hold_requests.get() + 1);
            let hook = h.hold_hook.borrow().clone();
            match hook {
                Some(hook) => hook(),
                None => Box::pin(async { Ok(Some(vec![])) }),
            }
        }
    }));
    adapters.inspect_legacy_goal_turn = Some(Rc::new({
        let fake = fake.clone();
        move |thread_id| {
            let h = fake();
            Box::pin(async move { Ok(h.legacy_turns.borrow().get(&thread_id).cloned()) })
        }
    }));
    adapters.thread_adapter = Some(Rc::new({
        let fake = fake.clone();
        move |thread_id| fake().thread_adapters.borrow().get(thread_id).cloned()
    }));
    adapters.stop_thread_session = Some(Rc::new({
        let fake = fake.clone();
        move |thread_id| {
            let h = fake();
            Box::pin(async move {
                if h.session_stop_throws.get() {
                    return Err(Error::new("agent host answered 503 to the session stop"));
                }
                h.order.borrow_mut().push(format!("stop-session:{thread_id}"));
                h.session_stops.borrow_mut().push(thread_id);
                Ok(())
            })
        }
    }));
    adapters.resume_goal_sessions = Some(Rc::new({
        let fake = fake.clone();
        move |thread_ids| {
            let h = fake();
            h.resume_calls.borrow_mut().push(thread_ids.clone());
            h.order.borrow_mut().push("resume-sessions".into());
            Box::pin(async move {
                if h.resume_refused.get() {
                    return Err(Error::new("agent host answered 503 to the goal session resume"));
                }
                Ok(Some(thread_ids))
            })
        }
    }));
    // An injected clock: the readiness deadline and the respawn backoff are both real windows, and a test must never wait on one.
    adapters.now = Rc::new({
        let fake = fake.clone();
        move || fake().now()
    });
    adapters.sleep = Rc::new(move |ms| {
        fake().advance(ms);
        Box::pin(async {})
    });
    let supervisor = AgentHostSupervisor::new(SupervisorOptions {
        appdir: h.dir.path().to_owned(),
        token_path,
        cwd: h.dir.path().to_owned(),
        env: IndexMap::new(),
        node_bin: "/usr/bin/node".into(),
        adapters,
        code_stamp: opts.code_stamp,
        pending_wake_cap_ms: opts.pending_wake_cap_ms,
        platform: None,
        create_client: None,
    });
    h.supervisor.set(supervisor).ok().unwrap();
    h
}

/// `setImmediate`: whatever is already settled runs its course.
async fn settle() {
    for _ in 0..8 {
        rt::promise::tick().await;
    }
}

/// "case 2: healthy + same protocol version adopts without spawning"
#[rt::test]
async fn case_2_healthy_and_the_same_protocol_version_adopts_without_spawning() {
    let h = make_harness(vec![plain()], Opts { seed_token: Some("tok"), ..Opts::default() });
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Healthy);
    assert_eq!(h.spawned(), 0, "an adopted host is never respawned");
    assert_eq!(h.sup().host_tokens().first().cloned().as_deref(), Some("tok"), "a live host's token must keep working");
    assert_eq!(h.instance().as_deref(), Some("host-1"));
}

#[rt::test]
async fn case_3_a_version_mismatch_adopts_first_then_restarts_once_drained() {
    let h = make_harness(vec![], deploy());
    mismatch_until_replaced(&h, &[]);
    h.init().await;
    assert_eq!(h.stop_requests.get(), 1, "the old host writes its continuation markers first");
    assert_eq!(h.spawned(), 1, "a replacement is spawned");
    assert_eq!(h.state(), AgentHostState::Healthy);
    assert!(!h.pending());
    assert_eq!(h.instance().as_deref(), Some("host-2"));
}

/// "case 3, updateAfterBoot: init returns with the old host adopted; the update runs as the next step"
///
/// The daemon's transports start listening when `init()` returns: they must not wait for the replacement host (6–9 s on a VPS); the old
/// host serves until the update right after.
#[rt::test]
async fn case_3_update_after_boot_init_returns_with_the_old_host_adopted_and_the_update_runs_as_the_next_step() {
    let h = make_harness(vec![], deploy());
    mismatch_until_replaced(&h, &[]);
    h.sup().init(SupervisorInitOptions { update_after_boot: true }).await.unwrap();
    assert_eq!(h.spawned(), 0, "no replacement was started inside the boot");
    assert_eq!(h.stop_requests.get(), 0, "the old host was not stopped inside the boot");
    assert_eq!(h.state(), AgentHostState::Healthy);
    assert_eq!(h.instance().as_deref(), Some("host-1"), "the old host serves meanwhile");
    assert!(h.pending());
    // The health tick is queued behind the update, so it returns once the update is done.
    h.check().await;
    assert_eq!(h.stop_requests.get(), 1);
    assert_eq!(h.spawned(), 1, "the replacement was started right after the boot");
    assert!(!h.pending());
    assert_eq!(h.instance().as_deref(), Some("host-2"));
}

/// A deploy that changes only host code used to leave the surviving host on the old code for as long as it lived (the protocol version was
/// the only signal). The old host reports the commit it started from; the daemon knows its own.
#[rt::test]
async fn case_3_a_moved_code_stamp_is_a_drain_restart_too_not_only_a_protocol_bump() {
    let h = make_harness(vec![], Opts { code_stamp: Some("b".repeat(40)), ..deploy() });
    h.hook(|h| match h.spawned() {
        0 => healthy(json!({ "codeStamp": "a".repeat(40) })),
        _ => healthy(json!({ "hostInstanceId": "host-2", "codeStamp": "b".repeat(40) })),
    });
    h.init().await;
    assert_eq!(h.stop_requests.get(), 1, "the old host writes its continuation markers first");
    assert_eq!(h.spawned(), 1, "a replacement is spawned");
    assert!(!h.pending());
    assert_eq!(h.instance().as_deref(), Some("host-2"));
}

#[rt::test]
async fn the_same_code_stamp_or_an_unknown_one_on_either_side_adopts_without_restarting() {
    let a = "a".repeat(40);
    let cases = [
        (json!(a), Some(a.clone()), "the same stamp"),
        (Value::Null, Some(a.clone()), "an older host that reports nothing is not restarted"),
        (json!(a), None, "a daemon outside a checkout never restarts on it"),
    ];
    for (host, daemon, why) in cases {
        let h = make_harness(vec![healthy(json!({ "codeStamp": host }))], Opts { code_stamp: daemon, ..deploy() });
        h.init().await;
        assert_eq!(h.spawned(), 0, "{why}");
        assert!(!h.pending(), "{why}");
    }
}

#[rt::test]
async fn case_3_a_version_mismatch_with_an_active_turn_adopts_and_waits() {
    let h = make_harness(vec![], deploy());
    mismatch_until_replaced(&h, &["thread-1"]);
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Healthy, "the in-flight turn keeps running");
    assert_eq!(h.spawned(), 0, "no restart while a thread has an active turn");
    assert!(h.pending());
}

#[rt::test]
async fn a_restart_deferred_for_6_h_warns_then_once_per_6_h_never_per_tick() {
    let h = make_harness(vec![], deploy());
    mismatch_until_replaced(&h, &["thread-1"]);
    h.init().await;
    let warnings = || h.logs.borrow().iter().filter(|line| line.starts_with("agent host restart pending")).count();
    let tick = async |ms: i64| {
        h.advance(ms);
        h.check().await;
    };
    for _ in 0..23 {
        tick(15 * 60_000).await;
    }
    assert_eq!(warnings(), 0, "under 6 h: the deferral line alone");
    tick(15 * 60_000).await;
    assert_eq!(warnings(), 1);
    for _ in 0..20 {
        tick(15_000).await;
    }
    assert_eq!(warnings(), 1, "not repeated on every tick");
    tick(6 * HOUR).await;
    assert_eq!(warnings(), 2, "repeated once the next 6 h have passed");
    assert_eq!(h.spawned(), 0, "and still never restarted under a running turn");
}

/// "case 4: a token rejection from a process that is not ours is FOREIGN — never killed"
#[rt::test]
async fn case_4_a_token_rejection_from_a_process_that_is_not_ours_is_foreign_and_never_killed() {
    let h = make_harness(vec![ProbeOutcome::Rejected], Opts { seed_token: Some("tok"), tmux: Tmux::None, ..Opts::default() });
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Foreign);
    assert_eq!(h.spawned(), 0, "a foreign listener is never killed or replaced");
}

/// Ownership is verified by the tmux service-session name, which a foreign process cannot be in; this is the lost-token-file recovery
/// path.
#[rt::test]
async fn a_token_rejection_from_our_own_service_session_is_a_stale_token_not_a_stranger() {
    let h = make_harness(vec![ProbeOutcome::Rejected, plain()], deploy());
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Healthy);
    assert_eq!(h.spawned(), 1);
    assert_ne!(h.sup().host_tokens().first().cloned().as_deref(), Some("tok"), "a fresh token is minted for the new host");
}

/// "case 5: nothing answers → spawn and poll READINESS"
#[rt::test]
async fn case_5_nothing_answers_so_spawn_and_poll_readiness() {
    let h = make_harness(vec![ProbeOutcome::Unreachable, plain()], Opts { tmux: Tmux::Running, ..Opts::default() });
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Healthy);
    assert_eq!(*h.spawns.borrow(), [false], "a fresh start never kills an unrelated session");
    let token = h.token_file().await;
    assert_eq!(h.sup().host_tokens().first().cloned(), token);
    assert!(token.unwrap().len() >= 32);
}

#[rt::test]
async fn a_host_that_never_reaches_readiness_leaves_the_supervisor_stopped_not_healthy() {
    let h = make_harness(vec![ProbeOutcome::Unreachable], Opts { tmux: Tmux::Running, ..Opts::default() });
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Stopped);
    assert!(!h.sup().is_healthy());
}

#[rt::test]
async fn a_replacement_that_becomes_ready_after_its_deadline_is_adopted_without_another_restart() {
    let h = make_harness(vec![], Opts { code_stamp: Some("b".repeat(40)), ..deploy() });
    let ready = Rc::new(Cell::new(false));
    h.host_exits_after_polls.set(Some(0));
    let replaced = ready.clone();
    h.hook(move |h| match (h.spawned(), replaced.get()) {
        (0, _) => healthy(json!({ "codeStamp": "a".repeat(40) })),
        (_, true) => healthy(json!({ "hostInstanceId": "host-2", "codeStamp": "b".repeat(40) })),
        _ => ProbeOutcome::NotReady { status: None },
    });

    h.init().await;
    assert_eq!(h.state(), AgentHostState::Stopped, "the initial readiness deadline elapsed");
    assert_eq!(h.spawned(), 1);

    ready.set(true);
    h.check().await;
    assert_eq!(h.state(), AgentHostState::Healthy);
    assert_eq!(h.instance().as_deref(), Some("host-2"));
    assert_eq!(h.spawned(), 1, "the now-ready replacement is adopted, not killed and respawned");
}

#[rt::test]
async fn health_supervision_respawns_a_dead_host_and_latches_error_after_the_cap() {
    let h = make_harness(vec![plain()], deploy());
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Healthy);
    h.queue(ProbeOutcome::Unreachable);
    // Each respawn attempt needs 2 misses.
    for _ in 0..15 {
        h.advance(120_000); // past the bounded backoff window
        h.check().await;
    }
    assert_eq!(h.state(), AgentHostState::Error);
    // Once latched, supervision stops hammering the host.
    let at_latch = h.spawned();
    h.check().await;
    assert_eq!(h.spawned(), at_latch);
    // The last one can still finish booting late, and is adopted then.
    h.queue(replacement());
    h.check().await;
    assert_eq!((h.state(), h.spawned()), (AgentHostState::Healthy, at_latch));
}

/// "a restart whose replacement could not be spawned is retried on the health tick"
#[rt::test]
async fn a_restart_whose_replacement_could_not_be_spawned_is_retried_on_the_health_tick() {
    let h = make_harness(vec![], Opts { spawn_throws: true, ..deploy() });
    h.host_exits_after_polls.set(Some(0));
    h.hook(|h| match (h.stop_requests.get(), h.spawned()) {
        (0, _) => healthy(json!({ "protocolVersion": STALE })),
        (_, 0) => ProbeOutcome::Unreachable,
        _ => replacement(),
    });
    h.init().await;
    assert_eq!(h.stop_requests.get(), 1, "the old host is gone");
    assert_eq!(h.state(), AgentHostState::Stopped);
    assert!(h.sup().status().reason.unwrap().contains("spawn failed"));

    h.spawn_throws.set(false);
    h.check().await; // miss 1 of 2
    h.check().await;
    assert_eq!(h.state(), AgentHostState::Healthy);
    assert_eq!(h.instance().as_deref(), Some("host-2"));
}

/// "a manual restart out of a latched error starts the respawn attempts over"
#[rt::test]
async fn a_manual_restart_out_of_a_latched_error_starts_the_respawn_attempts_over() {
    let h = make_harness(vec![ProbeOutcome::Unreachable], Opts { tmux: Tmux::Running, spawn_throws: true, ..Opts::default() });
    h.init().await;
    let tick = async || {
        h.advance(120_000);
        h.check().await;
    };
    for _ in 0..6 {
        tick().await;
    }
    assert_eq!(h.state(), AgentHostState::Error);

    assert_eq!(h.sup().restart_now().await.unwrap(), None);
    for _ in 0..5 {
        tick().await;
        assert_eq!(h.state(), AgentHostState::Stopped, "attempts are left");
    }
    tick().await;
    assert_eq!(h.state(), AgentHostState::Error);
}

/// A respawn that came up clears the attempt count, so a host that dies again right after waits half the base backoff.
#[rt::test]
async fn a_host_that_dies_right_after_a_good_respawn_is_respawned_from_1_s_on() {
    for (waited, respawned) in [(999, 1), (1_000, 2)] {
        let h = make_harness(vec![], deploy());
        // The host started by the n-th spawn is dead once `dead` passed n.
        let dead = Rc::new(Cell::new(0));
        let gone = dead.clone();
        h.hook(move |h| if h.spawned() < gone.get() { ProbeOutcome::Unreachable } else { plain() });
        h.init().await;
        dead.set(1);
        h.check().await;
        h.check().await;
        assert_eq!((h.spawned(), h.state()), (1, AgentHostState::Healthy));
        dead.set(2);
        h.check().await; // miss 1 of 2
        h.advance(waited);
        h.check().await;
        assert_eq!(h.spawned(), respawned, "{waited} ms after the respawn");
    }
}

#[rt::test]
async fn a_changed_host_instance_id_is_observable_a_restart_is_not_a_reconnect() {
    let h = make_harness(vec![plain()], deploy());
    h.init().await;
    h.queue(healthy(json!({ "hostInstanceId": "host-9" })));
    h.check().await;
    assert_eq!(h.instance().as_deref(), Some("host-9"));
}

#[rt::test]
async fn the_host_pid_is_in_the_kill_guards_protected_set() {
    let h = make_harness(vec![plain()], deploy());
    h.init().await;
    assert_eq!(h.sup().protected_pids(), [4242]);
}

#[rt::test]
async fn the_no_tmux_fallback_spawns_a_direct_child_and_protects_its_pid() {
    let h = make_harness(vec![ProbeOutcome::Unreachable, plain()], Opts { tmux: Tmux::None, ..Opts::default() });
    h.init().await;
    assert_eq!(h.spawned(), 1);
    assert!(h.sup().protected_pids().contains(&9191));
}

/// "a throwing tmux spawn NEVER rejects out of checkHealth (it would kill the daemon)"
///
/// `check_health` runs unawaited on a 15 s interval; a failing spawn must not surface as its failure. "duplicate session:
/// orqsvc-agent-host" is the common trigger: a kill racing the respawn.
#[rt::test]
async fn a_failing_tmux_spawn_never_fails_check_health() {
    let h = make_harness(vec![plain()], deploy());
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Healthy);

    h.queue(ProbeOutcome::Unreachable);
    h.spawn_throws.set(true);
    h.advance(120_000);
    h.check().await; // miss 1 of 2: no spawn yet
    h.advance(120_000);
    // How the interval calls it: nothing awaits it.
    let unawaited = h.sup().check_health();
    // A second call queues behind it, so awaiting that proves the first settled.
    h.advance(120_000);
    h.check().await;
    assert!(unawaited.peek().expect("settled").is_ok(), "a spawn failure must never fail check_health");
    // And it stays RETRYABLE, not latched, so the next tick tries again.
    assert_eq!(h.state(), AgentHostState::Stopped);
    assert!(h.sup().status().reason.unwrap().contains("spawn failed"));
    h.spawn_throws.set(false);
    h.queue(replacement());
    h.advance(120_000);
    h.check().await;
    assert_eq!(h.state(), AgentHostState::Healthy);
}

/// "a spawn that throws during boot adoption leaves the supervisor retryable"
#[rt::test]
async fn a_spawn_that_fails_during_boot_adoption_leaves_the_supervisor_retryable() {
    let h = make_harness(vec![ProbeOutcome::Unreachable], Opts { tmux: Tmux::Running, spawn_throws: true, ..Opts::default() });
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Stopped);
    assert!(!h.sup().is_healthy());
}

#[rt::test]
async fn a_leftover_service_session_is_killed_before_the_respawn() {
    let h = make_harness(vec![ProbeOutcome::Unreachable, plain()], deploy());
    h.init().await;
    assert_eq!(*h.spawns.borrow(), [true], "a wedged host must not hold the socket");
}

/// `handle_turn_settled` fires on ANY thread's turn settling, so the cached health can be up to a 15 s interval old: probe at T shows no
/// active turn, thread A starts one at T+2 s, thread B settles at T+4 s, and the stale empty list would kill the host with A's turn live.
#[rt::test]
async fn the_drain_restart_re_probes_a_stale_no_active_turn_never_kills_a_live_turn() {
    let h = make_harness(vec![healthy(json!({ "protocolVersion": STALE }))], deploy());
    h.init().await;
    // Boot adopted with an empty list; the host is busy NOW.
    h.queue(healthy(json!({ "protocolVersion": STALE, "activeTurnThreadIds": ["thread-A"] })));
    let after_init = h.spawned();
    h.sup().handle_turn_settled(None);
    // `check_health` queues behind the unawaited transition, so awaiting it proves that transition finished.
    h.check().await;
    assert_eq!(h.spawned(), after_init, "a fresh probe showed a live turn: no restart");
    assert!(h.pending(), "the restart is still owed");
}

/// A host whose event loop is blocked past the 5 s probe timeout (a large cold fold, a big read) looks exactly like a dead one.
/// Restarting on the first miss takes down every live turn.
#[rt::test]
async fn one_missed_probe_does_not_kill_a_healthy_but_busy_host() {
    let h = make_harness(vec![plain()], deploy());
    h.init().await;
    h.queue(ProbeOutcome::Unreachable);
    h.advance(120_000);
    h.check().await;
    assert_eq!(h.spawned(), 0, "the first miss is not evidence of death");
    h.advance(120_000);
    h.check().await;
    assert_eq!(h.spawned(), 1, "two consecutive misses do restart it");
}

/// The host answered `last` before it went silent: it is given 4 misses, not 2.
async fn assert_extra_patience(last: ProbeOutcome) {
    let h = make_harness(vec![last], deploy());
    h.init().await;
    h.queue(ProbeOutcome::Unreachable);
    for expected in [0, 0, 0, 1] {
        h.advance(120_000);
        h.check().await;
        assert_eq!(h.spawned(), expected, "the last good health reported work");
    }
}

#[rt::test]
async fn a_busy_host_gets_more_patience_before_it_is_killed() {
    assert_extra_patience(healthy(json!({ "activeTurnThreadIds": ["thread-A"] }))).await;
}

#[rt::test]
async fn a_single_answered_probe_clears_the_missed_probe_streak() {
    let h = make_harness(vec![plain()], deploy());
    h.init().await;
    for probe in [ProbeOutcome::Unreachable, plain(), ProbeOutcome::Unreachable] {
        h.queue(probe);
        h.advance(120_000);
        h.check().await;
    }
    assert_eq!(h.spawned(), 0, "the streak restarted, so this is miss 1 of 2");
}

/// "a silent host whose process is alive on a saturated box is starved, not dead — it is not restarted"
#[rt::test]
async fn a_silent_host_whose_process_is_alive_on_a_saturated_box_is_starved_not_dead() {
    let h = make_harness(vec![plain()], Opts { load_per_cpu: Some(15.0), ..deploy() });
    h.init().await;
    h.queue(ProbeOutcome::Unreachable);
    for _ in 0..6 {
        h.advance(15_000);
        h.check().await;
    }
    assert_eq!(h.spawned(), 0, "the host was alive and the box saturated");
    assert_eq!(h.state(), AgentHostState::Healthy);
    assert!(h.logged("(load 15.0 per CPU); not restarting a starved host"));
    h.queue(plain());
    h.advance(15_000);
    h.check().await;
    assert_eq!(h.spawned(), 0, "it answered once the load let it");
}

#[rt::test]
async fn a_starved_host_is_restarted_anyway_once_its_patience_runs_out() {
    let h = make_harness(vec![plain()], Opts { load_per_cpu: Some(15.0), ..deploy() });
    h.init().await;
    h.queue(ProbeOutcome::Unreachable);
    for _ in 0..2 {
        h.advance(15_000);
        h.check().await;
    }
    assert_eq!(h.spawned(), 0);
    h.advance(10 * 60_000);
    h.check().await;
    assert_eq!(h.spawned(), 1, "a wedged host on a busy box still recovers");
}

/// No tmux and no direct child of ours: nothing says the host is alive.
#[rt::test]
async fn a_saturated_box_does_not_shield_a_host_whose_process_is_gone() {
    let h = make_harness(vec![plain()], Opts { load_per_cpu: Some(15.0), tmux: Tmux::None, ..deploy() });
    h.init().await;
    h.queue(ProbeOutcome::Unreachable);
    for _ in 0..2 {
        h.advance(15_000);
        h.check().await;
    }
    assert_eq!(h.spawned(), 1);
}

/// `/stop` answers once the continuation markers are written; the teardown that follows closes the SOCKET FIRST and only then stops the
/// provider children. Killing the tmux session the moment the socket went quiet cut that teardown short (owner incident
/// 2026-09-23: one "Task stopped" row landed out of five). The supervisor therefore waits for the PROCESS: the service session ends when
/// its command exits.
#[rt::test]
async fn the_old_host_is_given_a_grace_window_to_exit_before_its_session_is_killed_a_closed_socket_is_not_enough() {
    let h = make_harness(vec![], deploy());
    h.host_exits_after_polls.set(Some(3));
    h.hook(|h| match (h.spawned(), h.stop_requests.get()) {
        (0, 0) => healthy(json!({ "protocolVersion": STALE })),
        // The socket is already closed: that is the first step of the teardown.
        (0, _) => ProbeOutcome::Unreachable,
        _ => replacement(),
    });
    h.init().await;
    assert_eq!(h.stop_requests.get(), 1);
    assert_eq!(h.killed_session_was_alive.get(), Some(false), "the kill came only after the session had ended");
    assert_eq!(h.spawned(), 1);
}

#[rt::test]
async fn the_grace_window_is_bounded_a_host_that_never_exits_is_killed_anyway() {
    let h = make_harness(vec![], deploy());
    // Always answers healthy and its session never ends: it never exits.
    mismatch_until_replaced(&h, &[]);
    h.init().await;
    assert_eq!(h.spawned(), 1, "the bounded grace lapsed and the restart proceeded");
    assert_eq!(h.killed_session_was_alive.get(), Some(true), "the wedged host was killed with its session alive");
}

/// What a fake host reports, changed while the test runs.
#[derive(Default)]
struct Work {
    active: RefCell<Vec<String>>,
    background: RefCell<Vec<String>>,
    pending_wakes: RefCell<Vec<Value>>,
}
fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}
/// A stale host doing `work` until the replacement is spawned.
fn working_until_replaced(h: &Harness, work: &Rc<Work>) {
    let work = work.clone();
    h.hook(move |h| match h.spawned() {
        0 => healthy(json!({
            "protocolVersion": STALE,
            "activeTurnThreadIds": *work.active.borrow(),
            "backgroundWorkThreadIds": *work.background.borrow(),
            "pendingWakes": *work.pending_wakes.borrow(),
        })),
        _ => replacement(),
    });
}

/// A subagent fleet or a background shell keeps running inside the provider process after the turn that launched it settled (the host's
/// liveness registry). The deploy of 2026-09-23 restarted the host the moment the parent's turn settled and killed five subagents
/// mid-work.
#[rt::test]
async fn case_3_live_background_work_blocks_the_drain_exactly_like_an_active_turn() {
    let h = make_harness(vec![], deploy());
    let work = Rc::new(Work { background: RefCell::new(ids(&["thread-1"])), ..Work::default() });
    working_until_replaced(&h, &work);
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Healthy, "the fleet keeps running");
    assert_eq!(h.spawned(), 0, "no restart while a thread has live background work");
    assert!(h.pending());
    // A turn settling somewhere does not open the window: the fresh probe still shows the work.
    h.sup().handle_turn_settled(None);
    h.check().await;
    assert_eq!(h.spawned(), 0);
    // The fleet finishes: the next health tick hands over.
    work.background.borrow_mut().clear();
    h.check().await;
    assert_eq!(h.stop_requests.get(), 1, "the old host writes its continuation markers");
    assert_eq!(h.spawned(), 1);
    assert_eq!(h.instance().as_deref(), Some("host-2"));
}

/// The daemon's own view, changed while the test runs.
fn daemon_view(ids: Option<Vec<String>>) -> (Rc<RefCell<Option<Vec<String>>>>, Opts) {
    let view = Rc::new(RefCell::new(ids));
    let read = view.clone();
    (view, Opts { daemon_background: Some(Rc::new(move || read.borrow().clone())), ..deploy() })
}

/// The host a deploy replaces predates `backgroundWorkThreadIds`. The daemon's summary poll already reads each thread's liveness.
#[rt::test]
async fn an_older_host_that_omits_the_background_field_is_still_held_by_the_daemons_own_liveness_view() {
    let (view, opts) = daemon_view(Some(ids(&["thread-1"])));
    let h = make_harness(vec![], opts);
    mismatch_until_replaced(&h, &[]);
    h.init().await;
    assert_eq!(h.spawned(), 0, "the daemon's own view blocks the drain");
    assert!(h.pending());
    *view.borrow_mut() = Some(vec![]);
    h.check().await;
    assert_eq!(h.spawned(), 0, "such a host cannot say whether a wake is pending: it gets the grace");
    h.advance(BACKGROUND_END_GRACE_MS);
    h.check().await;
    assert_eq!(h.spawned(), 1, "the fleet finished and the grace ran out; the next tick hands over");
}

/// "an older host is held while the daemon's view is still UNKNOWN — boot adoption runs before the first poll"
///
/// `init()` adopts and evaluates the drain before the summary service has polled once. For a host that reports no background field, an
/// empty daemon view would read as "nothing running".
#[rt::test]
async fn an_older_host_is_held_while_the_daemons_view_is_still_unknown() {
    let (view, opts) = daemon_view(None);
    let h = make_harness(vec![], opts);
    mismatch_until_replaced(&h, &[]);
    h.init().await;
    assert_eq!(h.spawned(), 0, "unknown is not 'none'");
    assert!(h.pending());
    *view.borrow_mut() = Some(vec![]);
    h.check().await;
    assert_eq!(h.spawned(), 1, "the first poll round found nothing running; hand over");
}

#[rt::test]
async fn a_host_that_reports_the_background_field_itself_is_never_held_by_an_unknown_daemon_view() {
    let (_view, opts) = daemon_view(None);
    let h = make_harness(vec![], opts);
    h.hook(|h| match h.spawned() {
        0 => healthy(json!({ "protocolVersion": STALE, "backgroundWorkThreadIds": [] })),
        _ => replacement(),
    });
    h.init().await;
    assert_eq!(h.spawned(), 1, "the host's own report is authoritative");
}

#[rt::test]
async fn a_host_with_only_background_work_gets_the_same_extra_patience_as_a_busy_one() {
    assert_extra_patience(healthy(json!({ "backgroundWorkThreadIds": ["thread-A"] }))).await;
}

// Agent goals: a continuing Codex goal starts its next turn within milliseconds of the last, so a deploy's drain used to wait out the
// whole goal, possibly hours. While the drain is blocked the supervisor asks the host to hold its continuing goals between two turns, and
// keeps asking: the hold is a lease the host drops once the asking stops.

/// "agent goals: every blocked drain evaluation asks the host to hold its continuing goals"
#[rt::test]
async fn goals_every_blocked_drain_evaluation_asks_the_host_to_hold_its_continuing_goals() {
    let h = make_harness(vec![], deploy());
    let work =
        Rc::new(Work { active: RefCell::new(ids(&["thread-G"])), background: RefCell::new(ids(&["thread-F"])), ..Work::default() });
    working_until_replaced(&h, &work);
    h.init().await;
    assert_eq!(h.hold_requests.get(), 1, "boot adoption's own evaluation asks at once");
    // A fleet in another tab blocks the drain too; whether goals are all that is in the way is the host's call, so the daemon asks whatever
    // the blocker.
    h.check().await;
    assert_eq!(h.hold_requests.get(), 2, "the 15 s health tick renews the lease");
    work.background.borrow_mut().clear();
    h.sup().handle_turn_settled(None);
    // Queued behind the settled turn's transition: awaiting it proves both ran.
    h.check().await;
    assert_eq!(h.hold_requests.get(), 4, "a settled turn, or ended background work, renews it too");
    assert_eq!(h.spawned(), 0, "nothing was cut while the drain was blocked");
    // The held goal's running turn settles and no next one starts: drained.
    work.active.borrow_mut().clear();
    h.sup().handle_turn_settled(None);
    h.check().await;
    assert_eq!(h.stop_requests.get(), 1, "the drain went ahead");
    assert_eq!(h.spawned(), 1);
    assert_eq!(h.instance().as_deref(), Some("host-2"));
    assert_eq!(h.hold_requests.get(), 4, "a drained host is restarted, never asked to hold");
}

/// "agent goals: no hold is asked for without a deploy waiting, or on a drained host"
#[rt::test]
async fn goals_no_hold_is_asked_for_without_a_deploy_waiting_or_on_a_drained_host() {
    // Busy, but nothing is waiting on it.
    let idle = make_harness(vec![healthy(json!({ "activeTurnThreadIds": ["thread-G"] }))], deploy());
    idle.init().await;
    idle.check().await;
    idle.sup().handle_turn_settled(None);
    idle.check().await;
    assert_eq!(idle.hold_requests.get(), 0, "no version restart is pending");

    // A deploy is waiting on a host that is already drained: the restart goes ahead.
    let drained = make_harness(vec![], deploy());
    mismatch_until_replaced(&drained, &[]);
    drained.init().await;
    assert_eq!(drained.spawned(), 1);
    assert_eq!(drained.hold_requests.get(), 0);
}

/// "agent goals: a manual restart never asks for a hold, even with a deploy's restart pending"
///
/// `POST /api/agent-host/stop` restarts at once; the host's `/stop` writes the resume marks that carry a continuing goal across it.
#[rt::test]
async fn goals_a_manual_restart_never_asks_for_a_hold_even_with_a_deploys_restart_pending() {
    let h = make_harness(vec![], deploy());
    mismatch_until_replaced(&h, &["thread-G"]);
    h.init().await;
    assert_eq!(h.hold_requests.get(), 1, "the blocked boot evaluation asked");
    h.sup().restart_now().await.unwrap();
    assert_eq!(h.stop_requests.get(), 1);
    assert_eq!(h.spawned(), 1);
    assert_eq!(h.hold_requests.get(), 1, "the manual restart itself asked nothing");
}

/// "agent goals: a failing hold request never stops the drain, and never prevents a later restart"
#[rt::test]
async fn goals_a_failing_hold_request_never_stops_the_drain_and_never_prevents_a_later_restart() {
    let h = make_harness(vec![], deploy());
    let work = Rc::new(Work { active: RefCell::new(ids(&["thread-G"])), ..Work::default() });
    working_until_replaced(&h, &work);
    h.hold(|| {
        Box::pin(async {
            rt::promise::tick().await;
            Err(Error::new("agent host request timed out"))
        })
    });
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Healthy, "a failed hold never fails boot adoption");
    settle().await;
    h.check().await;
    settle().await;
    h.sup().handle_turn_settled(None);
    settle().await;
    h.check().await;
    assert_eq!(h.hold_requests.get(), 4, "every blocked evaluation still asks");

    // An immediate failure has the same nonblocking policy as a later one.
    h.hold(|| Box::pin(async { Err(Error::new("agent host answered 503 to the goal hold")) }));
    settle().await;
    h.check().await;
    assert_eq!(h.state(), AgentHostState::Healthy);

    // The goal's turn settles with the hold still failing: the drain goes ahead.
    work.active.borrow_mut().clear();
    h.check().await;
    assert_eq!(h.stop_requests.get(), 1);
    assert_eq!(h.spawned(), 1);
    assert_eq!(h.instance().as_deref(), Some("host-2"));
}

/// "agent goals: a host that predates the route is not asked again, but another instance is"
///
/// The deploy that ships the goal hold finds a host without the route: its route-miss 404 reads `None`, and that deploy waits as it always did.
#[rt::test]
async fn goals_a_host_that_predates_the_route_is_not_asked_again_but_another_instance_is() {
    let h = make_harness(vec![], deploy());
    let instance = Rc::new(Cell::new("host-1"));
    let current = instance.clone();
    h.hook(move |_| {
        healthy(json!({ "protocolVersion": STALE, "activeTurnThreadIds": ["thread-G"], "hostInstanceId": current.get() }))
    });
    h.hold(|| Box::pin(async { Ok(None) }));
    h.init().await;
    h.check().await;
    h.sup().handle_turn_settled(None);
    h.check().await;
    assert_eq!(h.hold_requests.get(), 1, "asked once, then remembered");
    // Another instance, adopted in place, still stale, still busy, may know it.
    instance.set("host-1b");
    h.hold(|| Box::pin(async { Ok(Some(ids(&["thread-G"]))) }));
    h.check().await;
    assert_eq!(h.hold_requests.get(), 2);
}

/// A hold the fake host answers only when told to.
fn hold_on_demand(h: &Harness) -> Rc<RefCell<Option<Deferred<Held>>>> {
    let answer: Rc<RefCell<Option<Deferred<Held>>>> = Rc::default();
    let asked = answer.clone();
    h.hold(move || {
        let answer = Deferred::new();
        let promise = answer.promise();
        *asked.borrow_mut() = Some(answer);
        Box::pin(promise)
    });
    answer
}

/// "agent goals: boot adoption never waits for the hold — the daemon listens while the host answers"
#[rt::test]
async fn goals_boot_adoption_never_waits_for_the_hold_the_daemon_listens_while_the_host_answers() {
    let h = make_harness(vec![], deploy());
    h.hook(|_| healthy(json!({ "protocolVersion": STALE, "activeTurnThreadIds": ["thread-G"] })));
    let answer = hold_on_demand(&h);
    h.init().await;
    assert_eq!(h.state(), AgentHostState::Healthy, "adopted with the hold still unanswered");
    assert_eq!(h.hold_requests.get(), 1, "the request went out");
    // While it is in flight, evaluations ask nothing new: one request at a time.
    h.check().await;
    h.sup().handle_turn_settled(None);
    h.check().await;
    assert_eq!(h.hold_requests.get(), 1, "never a second request beside the first");
    let first = answer.borrow_mut().take().unwrap();
    first.resolve(Ok(Some(ids(&["thread-G"]))));
    settle().await;
    h.check().await;
    assert_eq!(h.hold_requests.get(), 2, "the next evaluation renews it");
}

/// "agent goals: a restart may overtake a hold in flight, and stays healthy after its late answer"
///
/// The host keeps a hold's mark when a stop overtakes it, so the restart never waits for the answer.
#[rt::test]
async fn goals_a_restart_may_overtake_a_hold_in_flight_and_stays_healthy_after_its_late_answer() {
    for late in [Ok(Some(ids(&["thread-G"]))), Err(Error::new("socket closed"))] {
        let h = make_harness(vec![], deploy());
        let work = Rc::new(Work { active: RefCell::new(ids(&["thread-G"])), ..Work::default() });
        working_until_replaced(&h, &work);
        let answer = hold_on_demand(&h);
        h.init().await;
        work.active.borrow_mut().clear();
        h.sup().handle_turn_settled(None);
        h.check().await;
        assert_eq!(h.stop_requests.get(), 1, "{late:?}: the drained host is restarted with the hold unanswered");
        assert_eq!(h.instance().as_deref(), Some("host-2"));
        let asked = answer.borrow_mut().take().unwrap();
        asked.resolve(late);
        settle().await;
        h.check().await;
        assert_eq!(h.instance().as_deref(), Some("host-2"));
        assert_eq!(h.state(), AgentHostState::Healthy);
    }
}

// Agent goals: a host from before the goal hold.

/// The deploy that ships the goal hold finds a host without the hold route (its 404
/// reads `None`) whose drain `threads` block, each running a Codex goal's turn.
async fn legacy_goal_host(threads: &[&str]) -> (Rc<Harness>, Rc<RefCell<Vec<String>>>) {
    let h = make_harness(vec![], deploy());
    let active = Rc::new(RefCell::new(ids(threads)));
    let running = active.clone();
    // As the host does: a stopped session's turn settles at once.
    h.hook(move |h| match h.spawned() {
        0 => {
            let active: Vec<String> = running.borrow().iter().filter(|id| !h.stops().contains(id)).cloned().collect();
            healthy(json!({ "protocolVersion": STALE, "activeTurnThreadIds": active, "backgroundWorkThreadIds": [] }))
        }
        _ => healthy(json!({ "hostInstanceId": "host-2", "backgroundWorkThreadIds": [] })),
    });
    h.hold(|| Box::pin(async { Ok(None) }));
    h.init().await;
    settle().await;
    (h, active)
}

/// A Codex goal's continuation, started `age_ms` ago on the harness clock.
fn goal_turn(h: &Harness, age_ms: i64) -> LegacyGoalTurn {
    thread_local!(static SEQ: Cell<usize> = const { Cell::new(0) });
    SEQ.set(SEQ.get() + 1);
    LegacyGoalTurn { goal_loop: true, turn_id: Some(format!("turn-{}", SEQ.get())), started_at: Some(h.now() - age_ms) }
}

/// "an older host: a Codex goal loop is stopped at its turn boundary, and the next host resumes its session"
#[rt::test]
async fn older_host_a_codex_goal_loop_is_stopped_at_its_turn_boundary_and_the_next_host_resumes_its_session() {
    let (h, active) = legacy_goal_host(&["thread-G"]).await;
    assert!(h.stops().is_empty(), "boot adoption only learns the host predates the hold");
    // The goal's turn is mid-way: left to finish.
    h.turn("thread-G", goal_turn(&h, 46_000));
    h.check().await;
    assert!(h.stops().is_empty(), "a turn mid-way keeps running");
    // It settles and Codex starts the next at once: the settled turn's own evaluation stops it seconds into it. That stop settles the
    // goal's turn, so the evaluation queued behind it (the health tick) finds the host drained and replaces it, then hands the new host the
    // stopped session.
    h.turn("thread-G", goal_turn(&h, 2_000));
    h.sup().handle_turn_settled(None);
    h.check().await;
    assert_eq!(h.stops(), ["thread-G"], "never stopped twice");
    assert_eq!(h.stop_requests.get(), 1);
    assert_eq!(h.instance().as_deref(), Some("host-2"));
    assert_eq!(*h.resume_calls.borrow(), [ids(&["thread-G"])]);
    {
        let order = h.order.borrow();
        let at = |step: &str| order.iter().position(|seen| seen == step).unwrap();
        let spawned = order.iter().rposition(|seen| seen == "spawn").unwrap();
        assert!(at("stop-session:thread-G") < spawned, "the session stop came first");
        assert!(at("resume-sessions") > spawned, "on the replacement, never the old host");
    }
    h.check().await;
    assert_eq!(h.resume_calls.borrow().len(), 1, "handed over once");
    active.borrow_mut().clear();
}

/// "an older host: two goal loops are each stopped at their OWN boundary"
#[rt::test]
async fn older_host_two_goal_loops_are_each_stopped_at_their_own_boundary() {
    let (h, active) = legacy_goal_host(&["thread-A", "thread-B"]).await;
    h.turn("thread-A", goal_turn(&h, 1_000));
    h.turn("thread-B", goal_turn(&h, 135_000));
    h.check().await;
    assert_eq!(h.stops(), ["thread-A"], "B is mid-turn");
    *active.borrow_mut() = ids(&["thread-B"]);
    h.turn("thread-B", goal_turn(&h, 500));
    h.sup().handle_turn_settled(None);
    h.check().await;
    assert_eq!(h.stops(), ["thread-A", "thread-B"]);
    active.borrow_mut().clear();
    h.check().await;
    assert_eq!(*h.resume_calls.borrow(), [ids(&["thread-A", "thread-B"])]);
}

/// "an older host: anything else in the way stops nothing, and the deploy waits as before"
#[rt::test]
async fn older_host_anything_else_in_the_way_stops_nothing_and_the_deploy_waits_as_before() {
    // A user's turn beside the goal: not a goal loop.
    let (beside, _) = legacy_goal_host(&["thread-G", "thread-U"]).await;
    beside.turn("thread-G", goal_turn(&beside, 1_000));
    beside.turn("thread-U", LegacyGoalTurn { goal_loop: false, ..goal_turn(&beside, 1_000) });
    beside.check().await;
    assert!(beside.stops().is_empty(), "a turn a user started keeps the drain waiting anyway");

    // A thread the daemon's own records name as Claude cannot be a Codex goal, whatever its snapshot says.
    let (claude, _) = legacy_goal_host(&["thread-G", "thread-C"]).await;
    claude.thread_adapters.borrow_mut().extend([("thread-C".into(), "claude".into()), ("thread-G".into(), "codex".into())]);
    claude.turn("thread-G", goal_turn(&claude, 1_000));
    claude.turn("thread-C", goal_turn(&claude, 1_000));
    claude.check().await;
    assert!(claude.stops().is_empty());

    // A thread whose snapshot cannot be read is never guessed at.
    let (unread, _) = legacy_goal_host(&["thread-G", "thread-X"]).await;
    unread.turn("thread-G", goal_turn(&unread, 1_000));
    unread.check().await;
    assert!(unread.stops().is_empty());

    // Background work anywhere.
    let busy = make_harness(vec![], deploy());
    busy.hook(|_| {
        let threads = json!({ "protocolVersion": STALE, "activeTurnThreadIds": ["thread-G"], "backgroundWorkThreadIds": ["thread-F"] });
        healthy(threads)
    });
    busy.hold(|| Box::pin(async { Ok(None) }));
    busy.init().await;
    settle().await;
    busy.turn("thread-G", goal_turn(&busy, 1_000));
    busy.check().await;
    assert!(busy.stops().is_empty(), "a fleet elsewhere keeps the drain waiting");

    // A host that answers the hold is held, never stopped.
    let modern = make_harness(vec![], deploy());
    modern.hook(|_| healthy(json!({ "protocolVersion": STALE, "activeTurnThreadIds": ["thread-G"], "backgroundWorkThreadIds": [] })));
    modern.init().await;
    settle().await;
    modern.turn("thread-G", goal_turn(&modern, 1_000));
    modern.check().await;
    assert!(modern.stops().is_empty());
}

/// "an older host: a stop that fails is tried again and handed over all the same; a hand-over the new host cannot take
/// is asked again"
#[rt::test]
async fn older_host_a_stop_that_fails_is_tried_again_and_a_hand_over_the_new_host_cannot_take_is_asked_again() {
    let (h, active) = legacy_goal_host(&["thread-G", "thread-H"]).await;
    h.turn("thread-G", goal_turn(&h, 1_000));
    h.turn("thread-H", goal_turn(&h, 1_000));
    h.session_stop_throws.set(true);
    h.check().await;
    assert!(h.stops().is_empty(), "nothing stopped");
    // The same turns, still young: tried again.
    h.session_stop_throws.set(false);
    h.check().await;
    assert_eq!(h.stops(), ["thread-G", "thread-H"]);
    // The replacement is up but cannot take them yet: asked again on the next tick.
    h.resume_refused.set(true);
    active.borrow_mut().clear();
    h.check().await;
    assert_eq!(h.instance().as_deref(), Some("host-2"));
    assert_eq!(h.resume_calls.borrow().len(), 1, "asked once the replacement was adopted");
    h.resume_refused.set(false);
    h.check().await;
    let both = ids(&["thread-G", "thread-H"]);
    assert_eq!(*h.resume_calls.borrow(), [both.clone(), both]);
    h.check().await;
    assert_eq!(h.resume_calls.borrow().len(), 2, "taken: never asked again");
}

/// "an older host: a stop whose reply is lost may still have landed — its thread is handed over"
#[rt::test]
async fn older_host_a_stop_whose_reply_is_lost_may_still_have_landed_so_its_thread_is_handed_over() {
    let (h, active) = legacy_goal_host(&["thread-G"]).await;
    h.turn("thread-G", goal_turn(&h, 1_000));
    // The host committed the stop, then the reply never came.
    h.session_stop_throws.set(true);
    h.check().await;
    active.borrow_mut().clear();
    h.check().await;
    assert_eq!(h.instance().as_deref(), Some("host-2"));
    assert_eq!(*h.resume_calls.borrow(), [ids(&["thread-G"])], "resumed on the replacement all the same");
}

/// "legacyGoalTurnOf: a Codex turn with no user message behind it, started as the one before ended, is a goal loop"
#[test]
fn legacy_goal_turn_of_a_codex_turn_with_no_user_message_started_as_the_one_before_ended_is_a_goal_loop() {
    // What `GET /threads/:id/thread` answers, the old host and this one alike.
    let snapshot = |adapter: &str, active: Value, turns: Option<Value>, approvals: Value| {
        let turns = turns.unwrap_or_else(|| {
            json!([
                { "turnId": "t1", "state": "completed", "userMessageId": "m1", "startedAt": "2026-09-25T10:00:00.000Z", "completedAt": "2026-09-25T10:00:59.000Z" },
                { "turnId": "t2", "state": "completed", "startedAt": "2026-09-25T10:00:59.050Z", "completedAt": "2026-09-25T10:01:59.000Z" },
                { "turnId": "t3", "state": "running", "startedAt": "2026-09-25T10:01:59.040Z" },
            ])
        });
        json!({
            "kind": "snapshot",
            "thread": {
                "head": { "adapter": adapter, "session": { "status": "running", "activeTurnId": active } },
                "turns": turns,
                "pending": { "approvals": approvals, "userInputs": [] },
            },
        })
    };
    let is_loop = |body: Value| legacy_goal_turn_of(&body).map(|turn| turn.goal_loop);
    let with_turns = |active: &str, turns: Value| is_loop(snapshot("codex", json!(active), Some(turns), json!([])));

    assert_eq!(
        legacy_goal_turn_of(&snapshot("codex", json!("t3"), None, json!([]))),
        Some(LegacyGoalTurn {
            goal_loop: true,
            turn_id: Some("t3".into()),
            started_at: rt::date::parse_ms("2026-09-25T10:01:59.040Z"),
        })
    );
    assert_eq!(is_loop(snapshot("claude", json!("t3"), None, json!([]))), Some(false), "Codex only");
    assert_eq!(
        with_turns(
            "t2",
            json!([
                { "turnId": "t1", "state": "completed", "userMessageId": "m1", "completedAt": "2026-09-25T10:00:59.000Z" },
                { "turnId": "t2", "state": "running", "startedAt": "2026-09-25T10:00:59.050Z" },
            ])
        ),
        Some(false),
        "the first turn after a user's is not a loop yet"
    );
    assert_eq!(
        with_turns(
            "t3",
            json!([
                { "turnId": "t2", "state": "completed", "completedAt": "2026-09-25T10:01:59.000Z" },
                { "turnId": "t3", "state": "running", "userMessageId": "m3", "startedAt": "2026-09-25T10:01:59.040Z" },
            ])
        ),
        Some(false),
        "a turn a user message opened"
    );
    assert_eq!(
        with_turns(
            "t3",
            json!([
                { "turnId": "t2", "state": "completed", "completedAt": "2026-09-25T10:01:59.000Z" },
                { "turnId": "t3", "state": "running", "startedAt": "2026-09-25T10:02:09.000Z" },
            ])
        ),
        Some(false),
        "started seconds after the last one ended: a /compact typed after a goal turn, not Codex continuing"
    );
    assert_eq!(
        with_turns(
            "t3",
            json!([
                { "turnId": "t2", "state": "completed" },
                { "turnId": "t3", "state": "running", "startedAt": "2026-09-25T10:01:59.040Z" },
            ])
        ),
        Some(false),
        "no end to measure the gap from"
    );
    assert_eq!(
        is_loop(snapshot("codex", json!("t3"), None, json!([{ "requestId": "r1" }]))),
        Some(false),
        "an open approval waits for the user"
    );
    assert_eq!(is_loop(snapshot("codex", Value::Null, None, json!([]))), None, "nothing running");
    assert_eq!(is_loop(snapshot("codex", json!("gone"), None, json!([]))), Some(false), "a turn the window lost");
    let bare = snapshot("codex", json!("t3"), None, json!([]))["thread"].clone();
    assert_eq!(is_loop(bare), None, "only the host's own envelope is read");
    for junk in [
        Value::Null,
        json!("x"),
        json!([]),
        json!({ "kind": "events" }),
        json!({ "kind": "snapshot", "thread": null }),
        json!({ "kind": "snapshot", "thread": { "head": 7 } }),
    ] {
        assert_eq!(legacy_goal_turn_of(&junk), None, "{junk}");
    }
}

/// "regenerated only when no host is alive". Rewriting it while the old host still answers leaves the daemon unable to authenticate
/// to the host it is waiting on.
#[rt::test]
async fn the_token_is_regenerated_after_the_old_session_is_killed_never_before() {
    let h = make_harness(vec![ProbeOutcome::Unreachable, plain()], deploy());
    h.init().await;
    assert_eq!(h.token_at_kill.borrow().as_deref(), Some("tok"), "the old token works until the old process is killed");
    let at_spawn = h.token_at_spawn.borrow().clone();
    assert_ne!(at_spawn.as_deref(), Some("tok"), "the new host starts with a freshly minted token");
    assert_eq!(at_spawn, h.sup().host_tokens().first().cloned());
}

/// the host's OWN session-start / background refresh must broadcast too, not just the explicit refresh route.
#[rt::test]
async fn a_moved_providers_revision_raises_agent_providers_changed() {
    let h = make_harness(vec![healthy(json!({ "providersRevision": 1 }))], deploy());
    h.init().await;
    assert_eq!(h.provider_revisions.get(), 0, "the first sighting is not a change");
    h.check().await;
    assert_eq!(h.provider_revisions.get(), 0, "an unchanged revision is not an event");
    h.queue(healthy(json!({ "providersRevision": 2 })));
    h.check().await;
    assert_eq!(h.provider_revisions.get(), 1);
}

#[rt::test]
async fn an_older_host_with_no_providers_revision_never_raises_the_event() {
    let h = make_harness(vec![plain()], deploy());
    h.init().await;
    h.check().await;
    assert_eq!(h.provider_revisions.get(), 0);
}

/// "hostSupports reads the ADOPTED host's capabilities: an older host has none (Agent Profiles)"
#[rt::test]
async fn host_supports_reads_the_adopted_hosts_capabilities_an_older_host_has_none() {
    let h = make_harness(vec![plain()], deploy());
    let supports = |level| h.sup().host_supports(AgentHostCapability::SessionProfiles, level);
    assert!(!supports(1), "no host adopted yet");
    h.init().await;
    assert!(h.sup().is_healthy());
    assert!(!supports(1), "a host that predates profiles");
    h.queue(healthy(json!({ "capabilities": { "sessionProfiles": 1 } })));
    h.check().await;
    assert!(supports(1));
    assert!(!supports(2), "a later level is not implied");
}

#[test]
fn agent_host_supports_tolerates_every_shape_an_older_or_odd_host_answers() {
    let supports = |health: Value| {
        let health: AgentHostHealthResponse = json::from_value(health).unwrap();
        agent_host_supports(Some(&health), AgentHostCapability::SessionProfiles, 1)
    };
    assert!(!agent_host_supports(None, AgentHostCapability::SessionProfiles, 1));
    assert!(!supports(json!({})));
    assert!(!supports(json!({ "capabilities": {} })));
    assert!(!supports(json!({ "capabilities": { "sessionProfiles": "1" } })));
    assert!(supports(json!({ "capabilities": { "sessionProfiles": 1 } })));
    assert!(supports(json!({ "capabilities": AGENT_HOST_CAPABILITIES })));
}

/// "the launch environment is built explicitly, never from process.env"
///
/// The daemon's own environment holds push and daemon secrets, and the host must never inherit them: exactly these entries.
#[test]
fn the_launch_environment_is_built_explicitly_never_from_the_process_environment() {
    let some = |value: &str| Some(value.to_owned());
    let env = build_agent_host_env(&AgentHostEnvInput {
        session_path: "/home/u/.local/bin:/usr/bin".into(),
        tmpdir: some("/var/lib/orquester/tmp"),
        home: some("/var/lib/orquester"),
        npm_config_prefix: some("/var/lib/orquester/.npm-global"),
        appdir: "/var/lib/orquester".into(),
        socket_path: "/var/lib/orquester/daemon/agent-host.sock".into(),
        daemon_socket_path: some("/var/lib/orquester/daemon/daemon.sock"),
    });
    assert_eq!(
        json!(env),
        json!({
            "PATH": "/home/u/.local/bin:/usr/bin",
            "ORQUESTER_APPDIR": "/var/lib/orquester",
            "ORQUESTER_AGENT_HOST": "1",
            "ORQUESTER_AGENT_HOST_SOCK": "/var/lib/orquester/daemon/agent-host.sock",
            // The socket the host calls back on for session tools.
            "ORQUESTER_DAEMON_SOCK": "/var/lib/orquester/daemon/daemon.sock",
            "NODE_ENV": "production",
            "TMPDIR": "/var/lib/orquester/tmp",
            "HOME": "/var/lib/orquester",
            "NPM_CONFIG_PREFIX": "/var/lib/orquester/.npm-global",
        })
    );
    let optional = build_agent_host_env(&AgentHostEnvInput {
        session_path: "/usr/bin".into(),
        appdir: "/a".into(),
        socket_path: "/a/s.sock".into(),
        ..AgentHostEnvInput::default()
    });
    for absent in ["TMPDIR", "HOME", "NPM_CONFIG_PREFIX", "ORQUESTER_DAEMON_SOCK"] {
        assert!(!optional.contains_key(absent), "{absent}");
    }
}

// Pending wakes (2026-10-23, thread bbd7145a): a background task that ends while no turn runs is handed to the agent by the provider, in a
// turn it starts by itself a second or so later. A restart in that gap lost the result. The host reports the gap (`pendingWakes`); the
// drain waits on it, for at most the cap, and an older host gets a grace after background work ends instead.

/// "pending wake: the bbd7145a timeline — the end defers the drain, the wake turn runs, its settle hands over"
#[rt::test]
async fn pending_wake_the_end_defers_the_drain_the_wake_turn_runs_its_settle_hands_over() {
    let h = make_harness(vec![], deploy());
    let thread = "bbd7145a";
    let work = Rc::new(Work { background: RefCell::new(ids(&[thread])), ..Work::default() });
    working_until_replaced(&h, &work);
    h.init().await;
    assert_eq!(h.spawned(), 0, "09:19:59: the subagent still works");

    // 09:20:10.905: its end. The host holds it as a pending wake.
    work.background.borrow_mut().clear();
    *work.pending_wakes.borrow_mut() = vec![json!({ "threadId": thread, "since": iso(h.now()) })];
    h.sup().handle_background_work_ended(Some(thread));
    h.check().await;
    assert_eq!(h.spawned(), 0, "the summary poll's 'background ended' no longer restarts at once");
    assert_eq!(h.stop_requests.get(), 0);
    assert!(h.logged("about to hand the agent a finished background task"), "{:?}", h.logs.borrow());
    let blockers = h.sup().restart_status().pending_restart.unwrap().blockers;
    assert_eq!(
        blockers.iter().map(|blocker| (blocker.thread_id.as_str(), blocker.kind.as_str())).collect::<Vec<_>>(),
        [(thread, "wake")],
        "Settings → Host status says what the restart waits on"
    );

    // 09:20:12: the wake turn starts. The host clears the wake, the turn holds.
    h.advance(1_500);
    work.pending_wakes.borrow_mut().clear();
    *work.active.borrow_mut() = ids(&[thread]);
    h.check().await;
    assert_eq!(h.spawned(), 0);

    // The wake turn settles: drained.
    h.advance(2_000);
    work.active.borrow_mut().clear();
    h.sup().handle_turn_settled(Some(thread));
    h.check().await;
    assert_eq!(h.stop_requests.get(), 1, "the drain goes ahead once the agent has its result");
    assert_eq!(h.spawned(), 1);
}

/// A wake the provider never acts on holds the drain for exactly `cap`.
async fn assert_wake_cap(pending_wake_cap_ms: Option<i64>, cap: i64) {
    let h = make_harness(vec![], Opts { pending_wake_cap_ms, ..deploy() });
    let wake = json!({ "threadId": "t1", "since": iso(h.now()) });
    let work = Rc::new(Work { pending_wakes: RefCell::new(vec![wake]), ..Work::default() });
    working_until_replaced(&h, &work);
    h.init().await;
    assert_eq!(h.spawned(), 0);
    h.advance(cap - 1);
    h.check().await;
    assert_eq!(h.spawned(), 0, "still inside the cap");
    h.advance(1);
    h.check().await;
    assert_eq!(h.spawned(), 1, "past the cap the restart goes ahead: the host's mark carries the result over");
}

#[rt::test]
async fn pending_wake_one_the_provider_never_acts_on_holds_the_drain_only_for_the_cap() {
    assert_wake_cap(None, PENDING_WAKE_DRAIN_CAP_MS).await;
}

#[rt::test]
async fn pending_wake_the_cap_is_configurable() {
    assert_wake_cap(Some(5_000), 5_000).await;
}

/// "pending wake: a host from before the field gets a grace after background work ends — a settled turn of that thread ends it"
#[rt::test]
async fn pending_wake_a_host_from_before_the_field_gets_a_grace_that_a_settled_turn_of_that_thread_ends() {
    let (view, opts) = daemon_view(Some(ids(&["t1"])));
    let h = make_harness(vec![], opts);
    mismatch_until_replaced(&h, &[]);
    h.init().await;
    assert_eq!(h.spawned(), 0);
    *view.borrow_mut() = Some(vec![]);
    h.sup().handle_background_work_ended(Some("t1"));
    h.check().await;
    assert_eq!(h.spawned(), 0, "the provider may be about to wake the agent");
    let blockers = h.sup().restart_status().pending_restart.unwrap().blockers;
    assert_eq!(blockers.iter().map(|blocker| blocker.kind.as_str()).collect::<Vec<_>>(), ["wake"]);
    // The wake came and went: its settle hands over at once.
    h.sup().handle_turn_settled(Some("t1"));
    h.check().await;
    assert_eq!(h.spawned(), 1);
}

/// "restart status: every blocker per thread — a turn, a shell with its command and age, a subagent"
#[rt::test]
async fn restart_status_lists_every_blocker_per_thread_a_turn_a_shell_with_its_command_and_age_a_subagent() {
    let h = make_harness(vec![], Opts { code_stamp: Some("f5aff27f7805aaaa".into()), ..deploy() });
    h.hook(|_| {
        healthy(json!({
            "codeStamp": "1570de7c8ee6bbbb",
            "activeTurnThreadIds": ["t-turn"],
            "backgroundWorkThreadIds": ["t-bg"],
            "pendingWakes": [],
            "backgroundTasks": [
                { "threadId": "t-bg", "taskId": "b1", "kind": "background", "since": "2026-10-23T09:00:00.000Z", "title": "Run the suite", "command": "pnpm test > /tmp/x.log", "stoppable": true },
                { "threadId": "t-bg", "taskId": "a1", "kind": "agent", "since": "2026-10-23T09:01:00.000Z", "stoppable": false },
            ],
        }))
    });
    h.init().await;
    assert_eq!(h.spawned(), 0);
    let status = h.sup().restart_status();
    assert_eq!(status.code_stamp.as_deref(), Some("1570de7c8ee6bbbb"));
    assert_eq!(status.checkout_code_stamp.as_deref(), Some("f5aff27f7805aaaa"));
    assert_eq!(
        json!(status.pending_restart.unwrap().blockers),
        json!([
            { "threadId": "t-turn", "kind": "turn" },
            { "threadId": "t-bg", "kind": "background", "taskId": "b1", "since": "2026-10-23T09:00:00.000Z", "stoppable": true, "title": "Run the suite", "command": "pnpm test > /tmp/x.log" },
            { "threadId": "t-bg", "kind": "agent", "taskId": "a1", "since": "2026-10-23T09:01:00.000Z", "stoppable": false },
        ])
    );
}

// a pending update waits for the drain for at most the grace, on a host whose `/stop` resumes what it cuts,
// and never forces one that cannot.

/// A stale host (moved code stamp) with a running turn until the replacement is spawned.
fn stale_busy_until_replaced(h: &Harness, continuation_revival: i64) {
    h.hook(move |h| match h.spawned() {
        0 => healthy(json!({
            "codeStamp": "a".repeat(40),
            "activeTurnThreadIds": ["t-busy"],
            "backgroundWorkThreadIds": [],
            "pendingWakes": [],
            "capabilities": { "continuationRevival": continuation_revival },
        })),
        _ => healthy(json!({
            "hostInstanceId": "host-2",
            "codeStamp": "b".repeat(40),
            "backgroundWorkThreadIds": [],
            "pendingWakes": [],
        })),
    });
}

#[rt::test(paused)]
async fn update_grace_a_busy_stale_host_that_resumes_chats_is_restarted_when_the_grace_runs_out_without_a_health_tick() {
    let h = make_harness(vec![], Opts { code_stamp: Some("b".repeat(40)), ..deploy() });
    stale_busy_until_replaced(&h, 1);
    h.host_exits_after_polls.set(Some(0));
    let pass_time = async |ms: i64| {
        h.advance(ms);
        rt::time::advance(ms as u64).await;
    };
    h.init().await;
    assert_eq!(h.spawned(), 0, "a busy host is not restarted at once");
    let status = h.sup().restart_status();
    assert_eq!(status.pending_restart.unwrap().restarts_at, Some(Some(iso(h.now() + AGENT_HOST_UPDATE_GRACE_MS))));
    assert_eq!(status.restart_resumes_chats, Some(true));

    pass_time(AGENT_HOST_UPDATE_GRACE_MS - 1).await;
    assert_eq!(h.stop_requests.get(), 0, "not before the grace is over");
    let replaced = Deferred::<()>::new();
    let seen = replaced.clone();
    let _subscription = h.sup().on_change(move |status| {
        if status.state == AgentHostState::Healthy && status.host_instance_id.as_deref() == Some("host-2") {
            seen.resolve(());
        }
    });
    pass_time(1).await;
    replaced.promise().await;
    settle().await;
    assert_eq!(h.stop_requests.get(), 1, "restarted through /stop, which marks the working chats for continuation");
    assert_eq!(h.spawned(), 1);
    assert_eq!(h.sup().restart_status().pending_restart, None);
}

#[rt::test(paused)]
async fn update_grace_a_host_without_continuation_revival_is_never_forced_it_waits_for_the_drain_without_limit() {
    let h = make_harness(vec![], Opts { code_stamp: Some("b".repeat(40)), ..deploy() });
    stale_busy_until_replaced(&h, 0);
    h.init().await;
    for _ in 0..8 {
        h.advance(AGENT_HOST_UPDATE_GRACE_MS);
        rt::time::advance(AGENT_HOST_UPDATE_GRACE_MS as u64).await;
        h.check().await;
    }
    assert_eq!(h.stop_requests.get(), 0, "its /stop would leave the chats it cuts stopped");
    assert_eq!(h.spawned(), 0);
    let status = h.sup().restart_status();
    assert_eq!(status.pending_restart.unwrap().restarts_at, Some(None));
    assert_eq!(status.restart_resumes_chats, Some(false));
}
