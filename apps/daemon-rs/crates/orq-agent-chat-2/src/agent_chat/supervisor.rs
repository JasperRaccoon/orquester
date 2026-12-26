//! Port of apps/daemon/src/agent-chat/supervisor.ts
//!
//! Supervision of the agent host process (spec §3.1 "Spawn and adoption", "Readiness is a gate", "No-tmux hosts", "Kill guard";
//! §8).
//!
//! The host is a tmux *service* session (`orqsvc-agent-host`) so `KillMode=process` leaves it running across a deploy. Boot
//! adoption is an **authenticated probe first** (so "the socket answers" and "the host can take work" are the same fact: the host
//! answers `/health` only after its command gate opens), a foreign listener is a hard error and is never killed, and a 15 s unref'd
//! health interval with bounded backoff supervises it afterwards.
//!
//! Every side effect is injected so the whole state machine is testable without a process.
//!
//! Split by concern, one `impl` block per file: [`contract`] (the types and seams), `supervision` (boot, health, restart),
//! `drain` (the version handover's drain, goal holds, legacy goals, blockers), `process` (tokens, clients, environment, spawn,
//! kill), `updates` (host updates Phase 2: switch, retiring hosts, adoption, routing) and `records` (the registry and the boot from
//! it).
use super::host_client::AgentHostClient;
use super::host_directory::HostEndpoint;
use super::host_registry::HostRegistryFile;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_support_1::agent_host::host_protocol::{AgentHostCapability, AgentHostHealthResponse, agent_host_supports};
use rt::events::{Emitter, Subscription};
use rt::{Deferred, LocalBoxFuture, Promise, str16};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};

pub mod contract;
mod drain;
mod process;
mod records;
mod supervision;
mod updates;

pub use contract::*;
pub use drain::legacy_goal_turn_of;
pub use process::{AGENT_HOST_SUBCOMMAND, build_agent_host_env};

/// Consecutive failed respawns after which the supervisor latches `error`.
const MAX_RESPAWNS: i64 = 5;

/// How long a pending wake (`AgentHostHealthResponse::pending_wakes`) holds a drain. A provider starts the turn that hands the
/// agent a finished background task within seconds (Claude: 1-5 s); one that has not after this long may never, and the deploy
/// goes ahead: the host's mark survives the restart, and the next host hands the agent the result itself.
pub const PENDING_WAKE_DRAIN_CAP_MS: i64 = 2 * 60_000;

/// A host from before `pendingWakes` cannot say a wake is pending, so the drain waits this long after a thread's background work
/// ended, unless a turn of that thread settled since, which was the wake.
pub const BACKGROUND_END_GRACE_MS: i64 = 60_000;

/// Host updates (spec 2026-11-01 P2.3 R20, P2.4 R26): how often each retiring host's `/health` is read (the summary cadence), so a
/// thread it released is adopted within about one poll.
pub const RETIRING_HOST_POLL_MS: i64 = 1_500;

/// Host updates (spec 2026-11-01 P2.4): a previous-version host that keeps the threads that were working when it retired, until
/// each is idle.
struct RetiringHost {
    generation: i64,
    health: RefCell<Option<AgentHostHealthResponse>>,
    /// What it owns, as last seen: only ever shrinks; what the primary adopts if it is gone.
    owned: RefCell<IndexSet<String>>,
    /// When it began retiring (epoch ms): the cap (R30) counts from here.
    retiring_since: i64,
    /// Start of its current unanswered-probe streak.
    first_miss_at: Cell<Option<i64>>,
    /// Being ended (drained, capped, dead): never ended twice.
    ending: Cell<bool>,
    /// I1: since when the daemon has been ending it without being able to confirm its process is gone. Until it is confirmed, its
    /// threads stay its own; it is killed again on the poll, at most every `HOST_KILL_RETRY_MS`.
    kill_unconfirmed_since: Cell<Option<i64>>,
    /// When the next kill attempt is due (adapter clock), while `kill_unconfirmed_since` is set.
    next_kill_at: Cell<i64>,
}

/// I1: a host the daemon tried to kill without being able to confirm it is gone, and that may own threads no other host's foreign
/// file lists: an update's failed replacement, or a recorded host that did not answer at boot. While any exists, no host that
/// would own every thread is spawned.
struct UnstoppableHost {
    reason: String,
    next_kill_at: Cell<i64>,
    /// What the confirmed kill unblocks (an update's undo), run once.
    on_gone: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>>,
}

/// P2.4 R26: a thread whose adoption keeps failing.
#[derive(Clone)]
struct AdoptionFailure {
    attempts: i64,
    since: i64,
    error: Option<String>,
}

/// What a switching primary keeps, once its `/retire` answered.
#[derive(Clone)]
struct SwitchKeeps {
    generation: i64,
    thread_ids: IndexSet<String>,
    since: i64,
    /// The generation starting to replace it.
    starting: i64,
}

/// Agent goals §5.7 bookkeeping for the host a pending version restart waits on, so each fact is logged once rather than per
/// evaluation. Scoped to ONE host instance (compare with `Rc::ptr_eq`): what another instance answered says nothing about this one.
struct GoalHoldState {
    host_instance_id: String,
    /// The host answered its route-miss 404: it predates §5.7 and is not asked again.
    unsupported: Cell<bool>,
    /// The held set last logged, sorted and space-joined; "" while nothing is held.
    held: RefCell<String>,
    /// The failure last logged, or `None` since the last answer.
    failure: RefCell<Option<String>>,
}

/// Owns the lifetime of the agent host; also the daemon's [`HostDirectory`](super::host_directory::HostDirectory). One instance
/// per daemon; created in `startDaemon` after `sessions.reattach()`.
pub struct AgentHostSupervisor {
    me: Weak<Self>,
    opts: SupervisorOptions,
    state: Cell<AgentHostState>,
    reason: RefCell<Option<String>>,
    /// The primary's last fresh health.
    health: RefCell<Option<AgentHostHealthResponse>>,
    /// Host updates (spec 2026-11-01 P2.2): the primary's generation. Every field that is not per generation describes this host.
    /// 0 until a registry or an update says else.
    primary_generation: Cell<i64>,
    /// Each generation's token, read or regenerated (only while no host of it is alive). Shared with the clients, which read it
    /// at call time.
    tokens: Rc<RefCell<IndexMap<i64, String>>>,
    /// Each generation's direct child (the no-tmux fallback).
    direct_handles: RefCell<IndexMap<i64, Rc<dyn DirectHostHandle>>>,
    /// Each generation's plain client, built once.
    clients: RefCell<IndexMap<i64, Rc<AgentHostClient>>>,
    /// P2.4: the retiring hosts, by generation. At most `MAX_RETIRING_HOSTS`.
    retiring: RefCell<IndexMap<i64, Rc<RetiringHost>>>,
    /// True once the registry is in play: it existed at boot, or an update retired a host. Until then nothing writes it, so a
    /// daemon that never updates keeps the single-host layout (R29).
    registry_in_use: Cell<bool>,
    /// What the registry held that this daemon does not manage: written back as it was.
    registry_kept: RefCell<HostRegistryFile>,
    /// The highest generation ever seen or handed out; the next one is above it.
    highest_generation: Cell<i64>,
    /// Registry writes, one after another (each writes the state at its turn).
    registry_writes: RefCell<Promise<()>>,
    /// P2.4 R23: set while the primary retires and its replacement starts; settles when done.
    switching: RefCell<Option<Deferred<()>>>,
    switch_keeps: RefCell<Option<SwitchKeeps>>,
    /// Settles once the switching primary's `/retire` answered (or the switch ended): a request waiting on the switch for a thread
    /// the old host keeps goes there then, not after the spawn. `None` once it has.
    retire_answer: RefCell<Option<Deferred<()>>>,
    /// I1: hosts whose kill could not be confirmed and that may own unlisted threads, by generation.
    unstoppable: RefCell<IndexMap<i64, Rc<UnstoppableHost>>>,
    /// The registry was unreadable, or named hosts this daemon cannot parse, and a live host could not be accounted for: why.
    /// Nothing is spawned or adopted until the boot is tried again and accounts for every live host.
    boot_blocked: RefCell<Option<String>>,
    /// One endpoint per generation and role (`"<generation>:<role>"`).
    endpoints: RefCell<IndexMap<String, HostEndpoint>>,
    /// P2.4 R26: each thread being adopted by the primary, until it is.
    adoptions: RefCell<IndexMap<String, Promise<()>>>,
    /// Which run of each thread's adoption is current (`cancel_adoption` supersedes one).
    adoption_tokens: RefCell<IndexMap<String, u64>>,
    next_adoption_token: Cell<u64>,
    /// I5: every thread whose adoption has not completed, persisted as the registry's `pendingAdoptions`: removed only once the
    /// primary adopted it, so a daemon that dies in between adopts it at boot.
    pending_adoption_ids: RefCell<IndexSet<String>>,
    /// P2.4 R26: the adoptions that failed, by thread, until they land.
    adopt_failures: RefCell<IndexMap<String, AdoptionFailure>>,
    /// The `POST …/adopt` requests on the wire, by adoption token: a `/retire` waits for them (I2).
    adopt_requests: RefCell<IndexMap<u64, Promise<rt::Result<AdoptOutcome>>>>,
    /// The host instance whose retire or replacement failed: Phase 1 for it (P2.6).
    phase2_refused_instance: RefCell<Option<String>>,
    /// Cancels the next retiring-host poll.
    cancel_retiring_poll: RefCell<Option<CancelTimer>>,
    /// Set by [`Self::stop`]: nothing is scheduled or retried after it.
    halted: Cell<bool>,
    pending_version_restart: Cell<bool>,
    respawn_attempts: Cell<i64>,
    next_respawn_at: Cell<i64>,
    /// Consecutive unreachable probes; cleared by any healthy adoption.
    missed_probes: Cell<i64>,
    /// When the current missed-probe streak began; meaningful only while `missed_probes > 0`.
    first_miss_at: Cell<i64>,
    /// The last logged reason a pending version restart was deferred.
    last_drain_deferral: RefCell<Option<String>>,
    /// When the pending restart was first deferred (adapter clock), or `None` while none waits.
    pending_restart_since: Cell<Option<i64>>,
    /// When the long-pending warning was last given.
    last_pending_warn_at: Cell<Option<i64>>,
    /// Cancels the timer that re-evaluates the drain when the update grace runs out (R12).
    cancel_grace_timer: RefCell<Option<CancelTimer>>,
    /// What the host a deploy waits on answered to its §5.7 goal hold.
    goal_hold: RefCell<Option<Rc<GoalHoldState>>>,
    /// The §5.7 hold request still waits for its answer: one at a time.
    goal_hold_in_flight: Cell<bool>,
    /// For a host from before `pendingWakes`: when each thread's background work was last seen ending (adapter clock), until a
    /// turn of it settles or the grace runs out ([`BACKGROUND_END_GRACE_MS`]).
    background_ended_at: RefCell<IndexMap<String, i64>>,
    /// The threads with background work at the last fresh probe, to see an end between two.
    last_background_threads: RefCell<IndexSet<String>>,
    /// Agent goals §5.7, a host from before the goal hold: the Codex threads whose session this daemon stopped at a turn boundary
    /// so the deploy could go ahead, their goals still active in Codex's own store: each owed a session resume on the next host.
    /// In memory: a daemon restarted before the handover forgets them, and those goals then wait for the user's next message.
    legacy_goal_resumes: RefCell<IndexSet<String>>,
    /// The running turn each legacy goal session was stopped in: never stopped twice for one turn.
    legacy_goal_stopped_turns: RefCell<IndexMap<String, Option<String>>>,
    /// True once `init()` has run. Distinguishes "never started" from "a spawn failed and the state is `stopped`": without it the
    /// health interval would see `stopped` and never retry.
    supervising: Cell<bool>,
    /// Set during an [`Self::init`] asked to `update_after_boot`: a stale host found by the boot is updated as the NEXT queued
    /// step instead of inside the boot, so `init()` returns with the old host adopted and serving.
    update_after_boot: Cell<bool>,
    /// Serialises every transition, so adoption, health and restart never interleave.
    queue: RefCell<Promise<()>>,
    listeners: Emitter<AgentHostStatus>,
}

impl AgentHostSupervisor {
    pub fn new(opts: SupervisorOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            opts,
            state: Cell::new(AgentHostState::Stopped),
            reason: RefCell::default(),
            health: RefCell::default(),
            primary_generation: Cell::new(0),
            tokens: Rc::default(),
            direct_handles: RefCell::default(),
            clients: RefCell::default(),
            retiring: RefCell::default(),
            registry_in_use: Cell::new(false),
            registry_kept: RefCell::default(),
            highest_generation: Cell::new(0),
            registry_writes: RefCell::new(Promise::resolved(())),
            switching: RefCell::default(),
            switch_keeps: RefCell::default(),
            retire_answer: RefCell::default(),
            unstoppable: RefCell::default(),
            boot_blocked: RefCell::default(),
            endpoints: RefCell::default(),
            adoptions: RefCell::default(),
            adoption_tokens: RefCell::default(),
            next_adoption_token: Cell::new(0),
            pending_adoption_ids: RefCell::default(),
            adopt_failures: RefCell::default(),
            adopt_requests: RefCell::default(),
            phase2_refused_instance: RefCell::default(),
            cancel_retiring_poll: RefCell::default(),
            halted: Cell::new(false),
            pending_version_restart: Cell::new(false),
            respawn_attempts: Cell::new(0),
            next_respawn_at: Cell::new(0),
            missed_probes: Cell::new(0),
            first_miss_at: Cell::new(0),
            last_drain_deferral: RefCell::default(),
            pending_restart_since: Cell::new(None),
            last_pending_warn_at: Cell::new(None),
            cancel_grace_timer: RefCell::default(),
            goal_hold: RefCell::default(),
            goal_hold_in_flight: Cell::new(false),
            background_ended_at: RefCell::default(),
            last_background_threads: RefCell::default(),
            legacy_goal_resumes: RefCell::default(),
            legacy_goal_stopped_turns: RefCell::default(),
            supervising: Cell::new(false),
            update_after_boot: Cell::new(false),
            queue: RefCell::new(Promise::resolved(())),
            listeners: Emitter::new(),
        })
    }

    /// The host as last seen.
    pub fn status(&self) -> AgentHostStatus {
        let health = self.health.borrow();
        AgentHostStatus {
            state: self.state.get(),
            host_instance_id: health.as_ref().map(|health| health.host_instance_id.clone()),
            protocol_version: health.as_ref().map(|health| health.protocol_version),
            pending_version_restart: self.pending_version_restart.get(),
            pid: self.host_pid(),
            reason: self.reason.borrow().clone(),
        }
    }

    /// True only when the host can take work right now.
    pub fn is_healthy(&self) -> bool {
        self.state.get() == AgentHostState::Healthy
    }

    /// True when the ADOPTED host advertises `capability` at `level` (TS default: 1) or above. False with no host, and for a host
    /// that predates the capability, including the old host a deploy's drain-restart is still waiting on, until the new one is
    /// adopted.
    pub fn host_supports(&self, capability: AgentHostCapability, level: i64) -> bool {
        self.is_healthy() && agent_host_supports(self.health.borrow().as_ref(), capability, level)
    }

    /// Fires on every state change, including a `host_instance_id` change (§8), until `off()`.
    pub fn on_change(&self, listener: impl Fn(&AgentHostStatus) + 'static) -> Subscription {
        self.listeners.on(listener)
    }

    fn set_state(&self, state: AgentHostState, reason: Option<String>) {
        self.state.set(state);
        *self.reason.borrow_mut() = reason;
        self.emit();
    }

    fn emit(&self) {
        self.listeners.emit(&self.status());
    }

    /// Runs `task` once every earlier transition is over, whatever became of it.
    fn transition<T: Clone + 'static>(&self, task: impl Future<Output = rt::Result<T>> + 'static) -> Promise<rt::Result<T>> {
        let previous = self.queue.borrow().clone();
        let run = rt::spawn(async move {
            // Never inside the caller: the queue must hold this run before its task can queue another.
            rt::promise::tick().await;
            previous.await;
            // Whoever awaited the previous run goes on before this one starts.
            rt::promise::tick().await;
            task.await
        });
        let settled = run.clone();
        *self.queue.borrow_mut() = rt::spawn(async move {
            let _ = settled.await;
        });
        run
    }

    /// What a future or a timer of this supervisor holds.
    fn rc(&self) -> Rc<Self> {
        self.me.upgrade().expect("a supervisor is only used through its Rc")
    }

    fn now(&self) -> i64 {
        (self.opts.adapters.now)()
    }

    /// Run `f` once after `ms`, without keeping anything alive for it; the answer cancels it.
    fn set_timer(&self, ms: i64, f: impl FnOnce() + 'static) -> CancelTimer {
        if let Some(own) = &self.opts.adapters.set_timer {
            return own(ms, Box::new(f));
        }
        let timer = rt::time::set_timeout(ms, f).unref();
        Rc::new(move || timer.clear())
    }

    async fn delay(&self, ms: i64) {
        let done = Deferred::<()>::new();
        let promise = done.promise();
        self.set_timer(ms, move || {
            done.resolve(());
        });
        promise.await;
    }

    /// True once `pending` settles within `ms`; false when the time ran out first.
    async fn settles_within(&self, pending: Promise<()>, ms: i64) -> bool {
        let settled = Deferred::<bool>::new();
        let cancel = {
            let settled = settled.clone();
            self.set_timer(ms, move || {
                settled.resolve(false);
            })
        };
        let answer = settled.promise();
        rt::spawn(async move {
            pending.await;
            if settled.resolve(true) {
                cancel();
            }
        })
        .detach();
        answer.await
    }

    fn log(&self, line: &str) {
        if let Some(logger) = &self.opts.adapters.logger {
            logger.log(line);
        }
    }
    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.adapters.logger {
            logger.warn(line);
        }
    }
    fn error(&self, line: &str) {
        if let Some(logger) = &self.opts.adapters.logger {
            logger.error(line);
        }
    }
}

/// A code stamp for a log line: its first 12 characters, or `unknown`.
fn short_stamp(stamp: Option<&str>) -> String {
    match stamp.filter(|stamp| !stamp.is_empty()) {
        Some(stamp) => str16::slice(stamp, 0, 12).into_owned(),
        None => "unknown".to_owned(),
    }
}

/// `health.codeStamp` when it is a string.
fn code_stamp_of(health: &AgentHostHealthResponse) -> Option<&str> {
    health.code_stamp.as_ref()?.as_deref()
}

/// One host's identity for a log line: instance, pid and code stamp.
fn describe_host(health: &AgentHostHealthResponse) -> String {
    format!("instance {}, pid {}, code {}", health.host_instance_id, health.pid, short_stamp(code_stamp_of(health)))
}

/// `[...new Set(list)].sort()`.
fn sorted<'a>(ids: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let mut ids: Vec<String> = ids.into_iter().collect::<IndexSet<_>>().into_iter().cloned().collect();
    rt::sort::sort(&mut ids);
    ids
}

#[cfg(test)]
#[path = "supervisor_test.rs"]
mod supervisor_test;

#[cfg(test)]
#[path = "supervisor_generations_test.rs"]
mod supervisor_generations_test;
