//! The version handover's drain: when a stale host may be restarted, what it waits on, the goal hold and the legacy goal handover
//! (`supervisor.ts`).
use super::{
    AgentHostSupervisor, BACKGROUND_END_GRACE_MS, GoalHoldState, LegacyGoalTurn, PENDING_WAKE_DRAIN_CAP_MS, code_stamp_of, sorted,
};
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_support_1::agent_host::host_protocol::{
    AGENT_HOST_PROTOCOL_VERSION, AGENT_HOST_UPDATE_GRACE_MS, AgentHostBackgroundTaskKind, AgentHostCapability, AgentHostHealthResponse,
    agent_host_supports,
};
use orq_agent_host_support_1::agent_host::support::code_stamp::code_stamps_differ;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentHostPendingRestart, AgentHostRestartBlocker, AgentHostRestartBlockerKind, AgentHostStatusResponse, AgentHostStuckAdoption,
};
use rt::date::iso;
use rt::str16;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A pending drain-restart deferred this long gets a warning, repeated once per this interval: a host that never drains keeps
/// running old code silently.
const RESTART_PENDING_WARN_MS: i64 = 6 * 60 * 60_000;

/// Agent goals §5.7, a host from before the goal hold: how young a Codex goal's running turn must be for the daemon to stop that
/// thread's session at the turn's boundary (`stop_legacy_goals_at_their_boundary`): at most this much of its work is lost; an older
/// one is left to finish, and its own boundary comes. In a goal loop the next turn is already running when the summary poll looks,
/// so no settled turn re-evaluates the drain: the 15 s health tick does, and the age is read after its probe and the snapshot reads
/// (≤ 5 s each). The window covers one tick and those reads with room to spare.
const LEGACY_GOAL_TURN_BOUNDARY_MS: i64 = 45_000;

/// Agent goals §5.7, a host from before the goal hold: how soon after the previous turn settled a turn must have started to be
/// Codex continuing a goal. Codex starts the next goal turn within milliseconds of the last one's end; a turn with no user message
/// that starts later (a `/compact` typed after a goal turn, which such a host records the same way) is not stopped.
const LEGACY_GOAL_CONTINUATION_GAP_MS: i64 = 3_000;

/// P2.4 R26: after this many failed attempts a thread's adoption is reported on the Host status page (`stuck_adoptions`) and
/// logged as an error: the chat is unreachable until it lands. It is still retried.
pub(super) const ADOPT_ATTEMPTS_BEFORE_REPORTING: i64 = 5;

impl AgentHostSupervisor {
    /// `GET /api/agent-host/status`: the host and the drain-restart a deploy left pending: why, since when, and what it waits on
    /// per thread, off the last fresh probe (at most one health interval old). Thread titles are the caller's to add.
    pub fn restart_status(&self) -> AgentHostStatusResponse {
        let health = self.health.borrow().clone();
        let status = self.status();
        let mut stuck: Vec<AgentHostStuckAdoption> = self
            .adopt_failures
            .borrow()
            .iter()
            .filter(|(_, failure)| failure.attempts >= ADOPT_ATTEMPTS_BEFORE_REPORTING)
            .map(|(thread_id, failure)| AgentHostStuckAdoption {
                thread_id: thread_id.clone(),
                thread_title: None,
                attempts: failure.attempts,
                since: iso(failure.since),
                error: failure.error.clone(),
            })
            .collect();
        rt::sort::sort_by(&mut stuck, |a, b| rt::intl::locale_compare(&a.thread_id, &b.thread_id));
        let mut retiring: Vec<_> = self.retiring.borrow().values().cloned().collect();
        retiring.sort_by_key(|host| host.generation);
        let mut response = AgentHostStatusResponse {
            state: status.state,
            // A healthy primary beside a host that could not be stopped still says why nothing spawns.
            reason: status.reason.or_else(|| self.unstoppable_reason()),
            host_instance_id: status.host_instance_id,
            pid: status.pid,
            code_stamp: health.as_ref().and_then(code_stamp_of).map(str::to_owned),
            checkout_code_stamp: self.opts.code_stamp.clone(),
            pending_restart: None,
            generation: Some(self.primary_generation.get()),
            restart_resumes_chats: Some(agent_host_supports(health.as_ref(), AgentHostCapability::ContinuationRevival, 1)),
            retiring_hosts: Some(retiring.iter().map(|host| self.retiring_status(host)).collect()),
            stuck_adoptions: Some(stuck).filter(|stuck| !stuck.is_empty()),
        };
        let Some(health) = health.filter(|_| self.pending_version_restart.get()) else { return response };
        let blockers = restart_blockers(&health, self.daemon_background_work().as_deref(), &self.pending_wake_threads(&health));
        response.pending_restart = Some(AgentHostPendingRestart {
            reason: self.stale_reason(&health),
            since: self.pending_restart_since.get().map(iso),
            deferred_by: self.last_drain_deferral.borrow().clone(),
            blockers,
            restarts_at: Some(self.grace_deadline(&health).map(iso)),
        });
        response
    }

    /// Re-evaluate the drain window (§3.1 case 3). Called when a turn settles, so a deploy's version handover happens the moment
    /// the host goes quiet rather than on the next 15 s tick. Still blocked, it renews the agent goals §5.7 hold instead.
    pub fn handle_turn_settled(&self, thread_id: Option<&str>) {
        // A turn that settled after the thread's background work ended was the wake an older host could not report: that thread
        // waits no longer.
        if let Some(thread_id) = thread_id {
            self.background_ended_at.borrow_mut().shift_remove(thread_id);
        }
        self.evaluate_drain_soon();
    }

    /// A thread's background work ended (the daemon's summary poll). It reopens the drain window as a settled turn does, but for a
    /// host that cannot report a pending wake, that thread first gets [`BACKGROUND_END_GRACE_MS`](super::BACKGROUND_END_GRACE_MS)
    /// for the provider to start the turn that hands the agent its result.
    pub fn handle_background_work_ended(&self, thread_id: Option<&str>) {
        if let Some(thread_id) = thread_id {
            let now = self.now();
            self.background_ended_at.borrow_mut().insert(thread_id.to_owned(), now);
        }
        self.evaluate_drain_soon();
    }

    fn evaluate_drain_soon(&self) {
        if !self.pending_version_restart.get() || !self.is_healthy() {
            return;
        }
        let me = self.rc();
        let evaluation = self.transition(async move {
            me.restart_if_drained().await;
            Ok(())
        });
        let me = self.rc();
        rt::spawn(async move {
            if let Err(error) = evaluation.await {
                me.error(&format!("agent host drain-restart failed {error:?}"));
            }
        })
        .detach();
    }

    /// The daemon-side liveness view (`None` = not known yet); no reader at all means "none". Only the primary's threads: the
    /// summary merges every host's (P2.4 R25), and work on a thread a retiring host owns neither holds the primary's drain nor is
    /// cut by its restart.
    pub(super) fn daemon_background_work(&self) -> Option<Vec<String>> {
        let Some(read) = &self.opts.adapters.background_work_thread_ids else { return Some(Vec::new()) };
        let mut view = read()?;
        view.retain(|thread_id| self.retiring_owner_of(thread_id).is_none() && !self.switch_keeps_thread(thread_id));
        Some(view)
    }

    /// Restart only once the host is genuinely drained, decided on a FRESH probe, never on `self.health`.
    ///
    /// `handle_turn_settled()` fires whenever *any* thread's turn settles, so the cached snapshot can be up to a health interval
    /// (15 s) old: probe at T shows no active turn, thread A starts one at T+2 s, thread B settles at T+4 s, and the stale empty
    /// list would let the restart kill the host with A's turn live. Readiness and drain are decided on a fresh report, never a
    /// cached one (§8, T3 `server-updates.md`). The mirror case only costs a delay.
    ///
    /// "Drained" means no active turn AND no live background work. A subagent fleet or a background shell keeps running inside the
    /// provider process after the turn that launched it settled, and a restart kills it exactly as it kills a turn (owner incident
    /// 2026-09-23: a code-only deploy restarted the host the moment the parent's turn settled, under five working subagents).
    /// Background work ending is reported by the daemon's summary poll; the 15 s health tick is the fallback.
    pub(super) async fn restart_if_drained(&self) {
        if !self.pending_version_restart.get() {
            return;
        }
        // I1: no replacement may start while a host that could not be stopped may own chats.
        if !self.unstoppable.borrow().is_empty() {
            return;
        }
        // Not healthy right now: the health tick owns it.
        let super::ProbeOutcome::Healthy { health } = self.probe(self.primary_generation.get()).await else { return };
        self.adopt(&health);
        if self.is_stale(&health) {
            self.pending_version_restart.set(true); // `adopt` clears it only on a match
        }
        if !self.pending_version_restart.get() {
            return;
        }
        let daemon_view = self.daemon_background_work();
        self.observe_background_ends(&health, daemon_view.as_deref());
        let pending_wakes = self.pending_wake_threads(&health);
        let Some(blockers) = drain_blockers(&health, daemon_view.as_deref(), &pending_wakes) else {
            *self.last_drain_deferral.borrow_mut() = None;
            self.drain_and_restart(false).await;
            return;
        };
        // Host updates (spec 2026-11-01 P2.4 R23): a host that can retire keeps its working chats while a new host on this
        // checkout's code takes everything else: nothing is waited on or interrupted. Phase 1 below is the fallback (P2.6).
        if self.phase2_available(&health) {
            use super::updates::SwitchOutcome::{Blocked, Drained, Restart, Switched, Unavailable};
            match self.retire_and_switch(&health, &blockers).await {
                Switched | Blocked => return,
                outcome @ (Drained | Restart) => {
                    *self.last_drain_deferral.borrow_mut() = None;
                    // Restart: the old host stays retired (its unretire failed), never left as the primary; its /stop marks what it
                    // keeps for continuation, and a new host takes all.
                    self.drain_and_restart(outcome == Restart).await;
                    return;
                }
                Unavailable => {}
            }
        }
        // Once per change of reason, not once per 15 s tick.
        if self.last_drain_deferral.borrow().as_deref() != Some(blockers.as_str()) {
            *self.last_drain_deferral.borrow_mut() = Some(blockers.clone());
            self.log(&format!("agent host restart deferred: {blockers}"));
        }
        self.warn_if_restart_long_pending(&blockers);
        // Spec 2026-11-01 P1.4 R12/R13: a host that resumes what a restart cuts waits for the drain only for the update grace, then
        // restarts through the same `/stop`, which marks every working chat for continuation. One that cannot keeps waiting without
        // limit.
        if let Some(deadline) = self.grace_deadline(&health) {
            if self.now() >= deadline {
                self.warn(&format!(
                    "agent host update grace ({} min) is over: restarting it under {blockers}; working chats are resumed on the new host",
                    AGENT_HOST_UPDATE_GRACE_MS / 60_000
                ));
                *self.last_drain_deferral.borrow_mut() = None;
                self.drain_and_restart(false).await;
                return;
            }
            self.arm_grace_timer(deadline);
        }
        // Agent goals §5.7. A continuing Codex goal starts its next turn within milliseconds of the last, so
        // `active_turn_thread_ids` is almost never empty and this drain used to wait out the whole goal: hours. Ask the host to hold
        // it between two turns: the running one finishes, none follows, and that settle re-runs this on a drained host
        // (`handle_turn_settled`). Asked on EVERY blocked evaluation (boot adoption, a settled turn, ended background work, the 15 s
        // tick) because the hold is a lease: when the asking stops (a withdrawn deploy) the host resumes what it held. Whatever the
        // blocker: only the host can tell whether goals are all that is in the way, and it holds nothing while a fleet in another
        // tab would leave a goal idle for as long as it ran. NOT awaited: supervision (boot adoption, before the daemon listens,
        // above all) never waits on the host's answer. A `/stop` that overtakes a hold still being applied is safe: the host skips a
        // pause queued behind it and keeps the mark of one it cut short.
        self.renew_goal_hold(&health.host_instance_id);
        let hold = self.goal_hold.borrow().clone();
        if hold.is_some_and(|hold| hold.unsupported.get() && hold.host_instance_id == health.host_instance_id) {
            self.stop_legacy_goals_at_their_boundary(&health).await;
        }
    }

    /// One agent goals §5.7 hold request against the host instance the drain waits on. It never fails and decides nothing about the
    /// drain. A failure is logged once per change of reason and simply asked again on the next evaluation: the lease outlives
    /// several missed renewals. A host that predates the route (`None`) is remembered and not asked again until a different instance
    /// is adopted: the deploy that ships §5.7 falls back to stopping Codex goal loops at their turn boundaries
    /// ([`Self::stop_legacy_goals_at_their_boundary`]), the next one holds. The held set is logged when it changes, never per tick:
    /// the host answers the whole set on every renewal.
    fn renew_goal_hold(&self, host_instance_id: &str) {
        if self.goal_hold_in_flight.replace(true) {
            return;
        }
        let (me, host_instance_id) = (self.rc(), host_instance_id.to_owned());
        rt::spawn(async move {
            me.request_goal_hold(host_instance_id).await;
            me.goal_hold_in_flight.set(false);
        })
        .detach();
    }

    async fn request_goal_hold(&self, host_instance_id: String) {
        let Some(request) = self.opts.adapters.request_hold_goals.clone() else { return };
        let known = self.goal_hold.borrow().clone().filter(|hold| hold.host_instance_id == host_instance_id);
        let hold = known.unwrap_or_else(|| {
            // A replacement or a respawn starts over: another instance may know the route, and it holds nothing yet.
            let hold = Rc::new(GoalHoldState {
                host_instance_id,
                unsupported: Cell::new(false),
                held: RefCell::default(),
                failure: RefCell::default(),
            });
            *self.goal_hold.borrow_mut() = Some(hold.clone());
            hold
        });
        if hold.unsupported.get() {
            return;
        }
        let answer = rt::spawn(request());
        // An answer already there is still news for the next evaluation, never for this one.
        rt::promise::tick().await;
        let answer = answer.await;
        // Answered after the supervisor moved on (the host replaced, or its restart no longer pending): nothing to learn, and
        // nothing to log.
        let current = self.goal_hold.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, &hold));
        if !current || !self.pending_version_restart.get() {
            return;
        }
        let held = match answer {
            Ok(held) => held,
            Err(error) => {
                if hold.failure.borrow().as_deref() != Some(error.message()) {
                    *hold.failure.borrow_mut() = Some(error.message().to_owned());
                    self.warn(&format!("agent host goal hold request failed; the restart keeps waiting {error:?}"));
                }
                return;
            }
        };
        *hold.failure.borrow_mut() = None;
        let Some(held) = held else {
            hold.unsupported.set(true);
            self.log("agent host predates the goal hold; once Codex goal loops are all that keep the restart waiting, their sessions are stopped at a turn boundary and resumed on the next host");
            return;
        };
        let ids = sorted(&held);
        let key = ids.join(" ");
        if key == *hold.held.borrow() {
            return;
        }
        *hold.held.borrow_mut() = key;
        self.log(&match ids.len() {
            0 => "agent host no longer holding goals for the restart".to_owned(),
            n => format!("agent host holding {n} continuing goal(s) for the restart"),
        });
    }

    /// Threads whose provider is about to wake the agent for a finished background task, so a restart now would lose its result:
    /// what the host reports (`pending_wakes`), each for at most the cap; for a host from before that field, every thread whose
    /// background work ended within the grace and no turn of which settled since.
    fn pending_wake_threads(&self, health: &AgentHostHealthResponse) -> Vec<String> {
        let now = self.now();
        if let Some(wakes) = &health.pending_wakes {
            let cap = self.opts.pending_wake_cap_ms.unwrap_or(PENDING_WAKE_DRAIN_CAP_MS);
            let held = wakes.iter().filter(|wake| rt::date::parse_ms(&wake.since).is_some_and(|since| now - since < cap));
            return held.map(|wake| wake.thread_id.clone()).collect::<IndexSet<_>>().into_iter().collect();
        }
        let grace = self.opts.background_end_grace_ms.unwrap_or(BACKGROUND_END_GRACE_MS);
        let mut ended = self.background_ended_at.borrow_mut();
        ended.retain(|_, ended_at| now - *ended_at < grace);
        ended.keys().cloned().collect()
    }

    /// An end of background work seen between two fresh probes, which the summary poll may not have reported
    /// ([`Self::handle_background_work_ended`]), starts the older host's grace too; work seen running again ends it.
    fn observe_background_ends(&self, health: &AgentHostHealthResponse, daemon_view: Option<&[String]>) {
        let working: IndexSet<String> = background_work_thread_ids(health, daemon_view).into_iter().collect();
        let now = self.now();
        let mut ended = self.background_ended_at.borrow_mut();
        for thread_id in self.last_background_threads.borrow().iter().filter(|id| !working.contains(*id)) {
            ended.entry(thread_id.clone()).or_insert(now);
        }
        for thread_id in &working {
            ended.shift_remove(thread_id);
        }
        *self.last_background_threads.borrow_mut() = working;
    }

    /// Agent goals §5.7 for a host from before the goal hold (its route-miss 404). Such a host knows nothing of goals and cannot
    /// pause one, and a continuing Codex goal starts its next turn within milliseconds of the last, so its drain would wait out the
    /// whole goal. So once the drain's ONLY blockers are Codex goal loops (every running turn one Codex started by itself, right
    /// after another it started) each goal thread's provider session is stopped the moment its next turn has just begun (within
    /// [`LEGACY_GOAL_TURN_BOUNDARY_MS`]), which loses seconds of that turn at most, and remembered: the next host resumes the
    /// session without a turn, and Codex continues the goal by itself: its own store kept it active
    /// ([`Self::resume_legacy_goal_sessions`]). A goal thread mid-turn is left for its own boundary. Anything else in the way (a
    /// turn a user started, background work anywhere or not known yet, a thread whose snapshot cannot be read, an open approval or
    /// question) stops nothing, and the deploy waits as it always did. A goal stopped while a sibling goal is still mid-turn, or
    /// before other work starts, waits idle for the restart: such a host cannot resume a session without a turn.
    async fn stop_legacy_goals_at_their_boundary(&self, health: &AgentHostHealthResponse) {
        let adapters = &self.opts.adapters;
        let (Some(inspect), Some(stop), Some(_)) =
            (&adapters.inspect_legacy_goal_turn, &adapters.stop_thread_session, &adapters.resume_goal_sessions)
        else {
            return;
        };
        // Background work anywhere keeps the drain waiting whatever the goals do, as does not knowing yet (`drain_blockers`' own
        // rule).
        let daemon_view = self.daemon_background_work();
        if health.background_work_thread_ids.is_none() && daemon_view.is_none() {
            return;
        }
        if !background_work_thread_ids(health, daemon_view.as_deref()).is_empty() || !self.pending_wake_threads(health).is_empty() {
            return;
        }
        let active: IndexSet<String> = health.active_turn_thread_ids.iter().cloned().collect();
        if active.is_empty() {
            return;
        }
        if let Some(adapter_of) = &adapters.thread_adapter
            && active.iter().any(|thread_id| adapter_of(thread_id).is_some_and(|adapter| adapter != "codex"))
        {
            return;
        }
        let turns = rt::promise::all_settled(active.iter().map(|thread_id| inspect(thread_id.clone()))).await;
        let turns: Option<Vec<LegacyGoalTurn>> =
            turns.into_iter().map(|turn| turn.ok().flatten().filter(|turn| turn.goal_loop)).collect();
        let Some(turns) = turns else { return };
        let now = self.now();
        for (thread_id, turn) in active.into_iter().zip(turns) {
            if turn.started_at.is_none_or(|started_at| now - started_at > LEGACY_GOAL_TURN_BOUNDARY_MS) {
                continue;
            }
            if turn.turn_id.is_some() && self.legacy_goal_stopped_turns.borrow().get(&thread_id) == Some(&turn.turn_id) {
                continue;
            }
            // Handed over whatever the stop answers: a stop that timed out or lost its reply may still have landed, and a session
            // resumed that was never stopped is only an idle one, while one stopped and never resumed leaves its goal waiting for
            // the user.
            self.legacy_goal_resumes.borrow_mut().insert(thread_id.clone());
            if let Err(error) = stop(thread_id.clone()).await {
                self.warn(&format!("could not stop Codex goal {thread_id}'s session for the restart; it keeps it waiting {error:?}"));
                continue;
            }
            self.log(&format!(
                "agent host predates the goal hold: stopped Codex goal {thread_id}'s session at a turn boundary for the restart; the next host resumes it"
            ));
            self.legacy_goal_stopped_turns.borrow_mut().insert(thread_id, turn.turn_id);
        }
    }

    /// Hand the host the goal sessions [`Self::stop_legacy_goals_at_their_boundary`] stopped: it resumes each without a turn, and
    /// Codex continues its goal. On a healthy host with no restart pending: right after the replacement is adopted, and again on
    /// every health tick until a host takes them. Never fails.
    pub(super) async fn resume_legacy_goal_sessions(&self) {
        let Some(resume) = &self.opts.adapters.resume_goal_sessions else { return };
        let thread_ids = sorted(&*self.legacy_goal_resumes.borrow());
        if thread_ids.is_empty() || !self.is_healthy() || self.pending_version_restart.get() {
            return;
        }
        match resume(thread_ids.clone()).await {
            // A host without the route cannot take them; a later one will.
            Ok(None) => {}
            Ok(Some(taken)) => {
                self.legacy_goal_resumes.borrow_mut().retain(|thread_id| !thread_ids.contains(thread_id));
                let missing = match thread_ids.len().saturating_sub(taken.len()) {
                    0 => String::new(),
                    n => format!(" ({n} no longer there)"),
                };
                self.log(&format!("agent host resuming {} Codex goal session(s) the restart stopped{missing}", taken.len()));
            }
            Err(error) => self.warn(&format!(
                "could not hand the stopped Codex goal sessions to the agent host; asking again on the next check {error:?}"
            )),
        }
    }

    /// Spec 2026-11-01 P1.4 R12/R13: when a pending restart of `health`'s host goes ahead although the host has not drained:
    /// `AGENT_HOST_UPDATE_GRACE_MS` after the restart was first deferred. `None` before that, and for a host without
    /// `continuationRevival`: its `/stop` would leave the chats it cut stopped, so it is never forced.
    fn grace_deadline(&self, health: &AgentHostHealthResponse) -> Option<i64> {
        let since = self.pending_restart_since.get()?;
        agent_host_supports(Some(health), AgentHostCapability::ContinuationRevival, 1).then_some(since + AGENT_HOST_UPDATE_GRACE_MS)
    }

    /// One timer at a time re-evaluates the drain at the grace deadline, without a health tick.
    fn arm_grace_timer(&self, deadline: i64) {
        if self.cancel_grace_timer.borrow().is_some() {
            return;
        }
        let me = self.me.clone();
        let cancel = self.set_timer((deadline - self.now()).max(0), move || {
            if let Some(me) = me.upgrade() {
                *me.cancel_grace_timer.borrow_mut() = None;
                me.evaluate_drain_soon();
            }
        });
        *self.cancel_grace_timer.borrow_mut() = Some(cancel);
    }

    pub(super) fn clear_grace_timer(&self) {
        let cancel = self.cancel_grace_timer.borrow_mut().take();
        if let Some(cancel) = cancel {
            cancel();
        }
    }

    /// A drain-restart deferred for [`RESTART_PENDING_WARN_MS`] or longer is worth a warning (the host keeps running old code for as
    /// long as it waits) once per that interval, never per 15 s tick. The clock starts at the first deferred evaluation and stops
    /// when the restart happens or is no longer needed.
    fn warn_if_restart_long_pending(&self, blockers: &str) {
        let now = self.now();
        let Some(since) = self.pending_restart_since.get() else {
            self.pending_restart_since.set(Some(now));
            self.last_pending_warn_at.set(None);
            return;
        };
        let pending_ms = now - since;
        if pending_ms < RESTART_PENDING_WARN_MS {
            return;
        }
        if self.last_pending_warn_at.get().is_some_and(|at| now - at < RESTART_PENDING_WARN_MS) {
            return;
        }
        self.last_pending_warn_at.set(Some(now));
        self.warn(&format!("agent host restart pending for {} h: {blockers}", pending_ms / 3_600_000));
    }

    /// §3.1 case 3: a protocol mismatch, or a known code stamp that moved.
    pub(super) fn is_stale(&self, health: &AgentHostHealthResponse) -> bool {
        health.protocol_version != AGENT_HOST_PROTOCOL_VERSION || code_stamps_differ(code_stamp_of(health), self.opts.code_stamp.as_deref())
    }

    pub(super) fn stale_reason(&self, health: &AgentHostHealthResponse) -> String {
        if health.protocol_version != AGENT_HOST_PROTOCOL_VERSION {
            return format!("agent host protocol {} != {AGENT_HOST_PROTOCOL_VERSION}", health.protocol_version);
        }
        let short = |stamp: Option<&str>| str16::slice(stamp.unwrap_or("undefined"), 0, 12).into_owned();
        format!("agent host code {} != {}", short(code_stamp_of(health)), short(self.opts.code_stamp.as_deref()))
    }
}

/// Threads with live background work: what the host reports (optional on the wire: an older host omits it) unioned with the
/// daemon's own liveness view.
fn background_work_thread_ids(health: &AgentHostHealthResponse, daemon_view: Option<&[String]>) -> Vec<String> {
    let reported = health.background_work_thread_ids.iter().flatten();
    reported.chain(daemon_view.into_iter().flatten()).cloned().collect::<IndexSet<_>>().into_iter().collect()
}

/// Everything of `health`'s host a restart would cut, per thread: running turns, itemised background tasks, background work it does
/// not itemise, and pending wakes (`wake_threads`).
pub(super) fn restart_blockers(
    health: &AgentHostHealthResponse,
    daemon_view: Option<&[String]>,
    wake_threads: &[String],
) -> Vec<AgentHostRestartBlocker> {
    let blocker = |thread_id: &str, kind: AgentHostRestartBlockerKind| AgentHostRestartBlocker {
        thread_id: thread_id.to_owned(),
        thread_title: None,
        kind,
        task_id: None,
        title: None,
        command: None,
        since: None,
        stoppable: None,
    };
    let mut blockers = Vec::new();
    for thread_id in health.active_turn_thread_ids.iter().collect::<IndexSet<_>>() {
        blockers.push(blocker(thread_id, AgentHostRestartBlockerKind::Turn));
    }
    let mut itemised: IndexSet<&str> = IndexSet::new();
    for task in health.background_tasks.iter().flatten() {
        itemised.insert(&task.thread_id);
        let kind = match task.kind {
            AgentHostBackgroundTaskKind::Agent => AgentHostRestartBlockerKind::Agent,
            _ => AgentHostRestartBlockerKind::Background,
        };
        blockers.push(AgentHostRestartBlocker {
            task_id: Some(task.task_id.clone()),
            since: Some(task.since.clone()),
            stoppable: Some(task.stoppable),
            title: task.title.clone(),
            command: task.command.clone(),
            ..blocker(&task.thread_id, kind)
        });
    }
    for thread_id in background_work_thread_ids(health, daemon_view) {
        if !itemised.contains(thread_id.as_str()) {
            blockers.push(blocker(&thread_id, AgentHostRestartBlockerKind::Work));
        }
    }
    let wakes: IndexMap<&str, &str> =
        health.pending_wakes.iter().flatten().map(|wake| (wake.thread_id.as_str(), wake.since.as_str())).collect();
    for thread_id in wake_threads {
        let since = wakes.get(thread_id.as_str()).map(|since| (*since).to_owned());
        blockers.push(AgentHostRestartBlocker { since, ..blocker(thread_id, AgentHostRestartBlockerKind::Wake) });
    }
    blockers
}

/// True while any thread has an active turn or live background work.
pub(super) fn host_has_work(health: &AgentHostHealthResponse, daemon_view: Option<&[String]>) -> bool {
    !health.active_turn_thread_ids.is_empty() || !background_work_thread_ids(health, daemon_view).is_empty()
}

/// Why the §3.1 drain cannot proceed yet, as one log-ready sentence, or `None` when the host is drained. A host that does not report
/// background work itself is held while the daemon's own view is still unknown: at boot the supervisor adopts before the summary poll
/// has run, and an empty view would otherwise read as "nothing running" and kill a fleet on the very deploy that ships this rule.
fn drain_blockers(health: &AgentHostHealthResponse, daemon_view: Option<&[String]>, pending_wakes: &[String]) -> Option<String> {
    if health.background_work_thread_ids.is_none() && daemon_view.is_none() {
        return Some(
            "background work not known yet (the host predates the health field; waiting for the first summary poll)".to_owned(),
        );
    }
    let parts: Vec<String> = [
        (health.active_turn_thread_ids.len(), "with an active turn"),
        (background_work_thread_ids(health, daemon_view).len(), "with live background work"),
        (pending_wakes.len(), "about to hand the agent a finished background task"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| format!("{count} thread(s) {what}"))
    .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// Agent goals §5.7: [`LegacyGoalTurn`] off what a host from before the goal hold answered `GET /threads/:id/thread`
/// (`{kind: "snapshot", thread}`), another version's wire data, read field-wise. `None` when it names no running turn to judge (the
/// turn settled since `/health` was read, or the body is not a snapshot). A turn "Codex started by itself" is a turn row without a
/// `userMessageId`, and a goal CONTINUES only when it started within 3 s of the previous turn's end.
pub fn legacy_goal_turn_of(body: &Value) -> Option<LegacyGoalTurn> {
    if body.get("kind").and_then(Value::as_str) != Some("snapshot") {
        return None;
    }
    let snapshot = body.get("thread")?;
    let head = snapshot.get("head").filter(|head| head.is_object())?;
    let active_turn_id = head.get("session").and_then(|session| session.get("activeTurnId")).and_then(Value::as_str)?;
    let turns = snapshot.get("turns").and_then(Value::as_array);
    let turns: Vec<&Value> = turns.into_iter().flatten().filter(|turn| turn.is_object()).collect();
    let at = turns.iter().position(|turn| turn.get("turnId").and_then(Value::as_str) == Some(active_turn_id));
    let running = at.map(|at| turns[at]);
    let previous = at.and_then(|at| at.checked_sub(1)).map(|at| turns[at]);
    let open = |name: &str| snapshot.get("pending").and_then(|pending| pending.get(name)).and_then(Value::as_array).map_or(0, Vec::len);
    let time = |turn: Option<&Value>, name: &str| turn?.get(name)?.as_str().and_then(rt::date::parse_ms);
    let started_at = time(running, "startedAt");
    let provider_started = |turn: Option<&Value>| turn.is_some_and(|turn| !turn.get("userMessageId").is_some_and(Value::is_string));
    let continued = started_at.zip(time(previous, "completedAt")).is_some_and(|(at, ended)| at - ended <= LEGACY_GOAL_CONTINUATION_GAP_MS);
    Some(LegacyGoalTurn {
        goal_loop: head.get("adapter").and_then(Value::as_str) == Some("codex")
            && provider_started(running)
            && provider_started(previous)
            && continued
            && open("approvals") + open("userInputs") == 0,
        turn_id: Some(active_turn_id.to_owned()),
        started_at,
    })
}
