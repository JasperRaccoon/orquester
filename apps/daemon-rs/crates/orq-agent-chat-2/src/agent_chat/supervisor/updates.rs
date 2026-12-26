//! Host updates (spec 2026-11-01 Phase 2, `supervisor.ts`): the switch, the retiring hosts, adoption, and who serves a thread.
//!
//! State: one primary (`primary_generation`) and up to `MAX_RETIRING_HOSTS` retiring hosts (`retiring`). An update moves the primary
//! through `switching` (retire → spawn the next generation → promote, or unretire on failure); each retiring host is polled until it
//! owns nothing (exit), dies (adopt what it owned), or reaches the cap (stop, adopt). Every thread a retiring host stops owning is
//! adopted by the primary before any request for it reaches the primary (`adoptions`, `host_for_thread`).
use super::drain::ADOPT_ATTEMPTS_BEFORE_REPORTING;
use super::process::HOST_EXIT_GRACE_MS;
use super::{AdoptionFailure, AgentHostState, AgentHostSupervisor, ProbeOutcome, RETIRING_HOST_POLL_MS, RetiringHost, SwitchKeeps, UnstoppableHost, describe_host};
use crate::agent_chat::host_directory::{HostDirectory, HostEndpoint, HostRole};
use async_trait::async_trait;
use indexmap::IndexSet;
use orq_agent_host_support_1::agent_host::host_protocol::{
    AGENT_HOST_PROTOCOL_VERSION, AGENT_HOST_RETIRE_MAX_MS, AgentHostCapability, AgentHostHealthResponse, MAX_RETIRING_HOSTS,
    agent_host_supports,
};
use rt::{Deferred, Error};
use std::rc::Rc;

/// P2.4 R28: a retiring host that answers nothing for this long is taken as gone although its process is still there.
const RETIRING_HOST_UNRESPONSIVE_MS: i64 = 60_000;

/// I1: a host whose kill could not be confirmed is killed again at most this often.
const HOST_KILL_RETRY_MS: i64 = 30_000;

/// P2.4 R26: an adoption is retried until it lands, with this backoff.
const ADOPT_RETRY_BASE_MS: i64 = 1_000;
const ADOPT_RETRY_MAX_MS: i64 = 30_000;

/// P2.3 R21: `/unretire` is retried this many times before the update gives the old host up.
const UNRETIRE_ATTEMPTS: i64 = 3;
const UNRETIRE_RETRY_MS: i64 = 1_000;

/// P2.4 R23/R26: the longest [`HostDirectory::host_for_thread`] holds a request for a switch or an adoption in flight.
const ROUTE_WAIT_MS: i64 = 20_000;

/// What [`AgentHostSupervisor::retire_and_switch`] came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SwitchOutcome {
    /// The next generation is the primary.
    Switched,
    /// Nothing ran on the old host any more: today's restart.
    Drained,
    /// The old host serves everything as before: Phase 1.
    Unavailable,
    /// The old host could not be unretired, so it is never left as a retiring primary: the caller restarts it (Phase 1, its
    /// `/stop` marks what it keeps).
    Restart,
    /// The new host's kill could not be confirmed (I1), so the old one keeps its chats and takes nothing back until it is
    /// ([`AgentHostSupervisor::retry_unstoppable`]).
    Blocked,
}

/// Why a retiring host is ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EndCause {
    Drained,
    Cap,
    Limit,
    Restart,
    Protocol,
}

/// What one thread's adoption came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdoptionEnd {
    /// The primary adopted it (or had it, or it is gone).
    Adopted,
    /// A retiring host owns it now (nothing to adopt: never sent to the primary, I1/I4).
    Owned,
    /// Supervision stopped or the run was cancelled.
    Halted,
}

#[async_trait(?Send)]
impl HostDirectory for AgentHostSupervisor {
    /// The primary, or `None` while none is ready: a restart, or an update's switch.
    fn primary(&self) -> Option<HostEndpoint> {
        let ready = self.is_healthy() && self.switching.borrow().is_none();
        ready.then(|| self.endpoint(self.primary_generation.get(), HostRole::Primary))
    }

    /// The primary (when ready) first, then every retiring host: the old primary mid-switch too.
    fn hosts(&self) -> Vec<HostEndpoint> {
        let mut hosts: Vec<HostEndpoint> = self.primary().into_iter().collect();
        // Mid-switch, and after a failed one whose replacement is not confirmed gone: the old primary.
        if self.switching.borrow().is_some() || self.switch_keeps.borrow().is_some() {
            hosts.push(self.endpoint(self.primary_generation.get(), HostRole::Retiring));
        }
        let mut generations: Vec<i64> = self.retiring.borrow().keys().copied().collect();
        generations.sort_by(|a, b| b.cmp(a));
        hosts.extend(generations.into_iter().map(|generation| self.endpoint(generation, HostRole::Retiring)));
        hosts
    }

    /// The host `thread_id`'s requests go to: the retiring host that owns it, else the primary, once no switch and no adoption of it
    /// is in flight (I2). `None` when no host can serve it within 20 s (no primary, or an adoption still failing): the caller
    /// answers 503.
    async fn host_for_thread(&self, thread_id: &str) -> rt::Result<Option<HostEndpoint>> {
        let deadline = self.now() + ROUTE_WAIT_MS;
        loop {
            if let Some(owner) = self.retiring_owner_of(thread_id) {
                return Ok(Some(self.endpoint(owner, HostRole::Retiring)));
            }
            let kept_by = self.switch_keeps.borrow().as_ref().filter(|keeps| keeps.thread_ids.contains(thread_id)).map(|k| k.generation);
            if let Some(generation) = kept_by {
                return Ok(Some(self.endpoint(generation, HostRole::Retiring)));
            }
            // Until the old primary's `/retire` answers, any thread may be one it keeps: wait for that answer, not for the whole switch
            // (the old host serves what it keeps throughout).
            let switching = self.switching.borrow().as_ref().map(Deferred::promise);
            let pending = match switching {
                Some(switching) => Some(self.retire_answer.borrow().as_ref().map(Deferred::promise).unwrap_or(switching)),
                None => self.adoptions.borrow().get(thread_id).cloned(),
            };
            let Some(pending) = pending else { return Ok(self.primary()) };
            let left = deadline - self.now();
            if left <= 0 || !self.settles_within(pending, left).await {
                return Ok(None);
            }
        }
    }

    /// Every retiring host's owned set is re-read: one that released the thread before our poll saw it has it adopted now, and a
    /// thread none of them still owns is the primary's to adopt. A thread a retiring host still lists, or that cannot be re-read, is
    /// never moved on a 409 alone (I1). Either way the adoption is awaited (bounded) before the caller retries once.
    async fn ownership_stale(&self, thread_id: &str, _generation: i64) -> rt::Result<()> {
        self.refresh_retiring_ownership().await;
        if self.retiring_owner_of(thread_id).is_none() && !self.switch_keeps_thread(thread_id) {
            self.start_adoption(thread_id);
            self.persist_registry().await;
        }
        let adoption = self.adoptions.borrow().get(thread_id).cloned();
        if let Some(adoption) = adoption {
            self.settles_within(adoption, ROUTE_WAIT_MS).await;
        }
        Ok(())
    }
}

impl AgentHostSupervisor {
    /// One stable endpoint object per generation and role.
    fn endpoint(&self, generation: i64, role: HostRole) -> HostEndpoint {
        let key = format!("{generation}:{}", role.as_str());
        let known = self.endpoints.borrow().get(&key).cloned();
        known.unwrap_or_else(|| {
            let endpoint = HostEndpoint { generation, role, client: self.client_for(generation) };
            self.endpoints.borrow_mut().insert(key, endpoint.clone());
            endpoint
        })
    }

    /// The retiring host that still owns `thread_id` as last seen, or `None`.
    pub(super) fn retiring_owner_of(&self, thread_id: &str) -> Option<i64> {
        self.retiring.borrow().values().find(|host| host.owned.borrow().contains(thread_id)).map(|host| host.generation)
    }

    /// Whether a switching primary keeps `thread_id`.
    pub(super) fn switch_keeps_thread(&self, thread_id: &str) -> bool {
        self.switch_keeps.borrow().as_ref().is_some_and(|keeps| keeps.thread_ids.contains(thread_id))
    }

    /// P2.6: whether a busy stale primary can retire instead of waiting for its drain.
    pub(super) fn phase2_available(&self, health: &AgentHostHealthResponse) -> bool {
        self.opts.adapters.request_retire.is_some()
            && agent_host_supports(Some(health), AgentHostCapability::Retire, 1)
            // A protocol change is still a hard restart: the daemon cannot route to both versions.
            && health.protocol_version == AGENT_HOST_PROTOCOL_VERSION
            && self.phase2_refused_instance.borrow().as_deref() != Some(health.host_instance_id.as_str())
            // I1/I3: a foreign file cannot list what a host that could not be stopped owns.
            && self.unstoppable.borrow().is_empty()
    }

    pub(super) fn next_generation(&self) -> i64 {
        let highest = self.highest_generation.get().max(self.primary_generation.get());
        let next = self.retiring.borrow().keys().fold(highest, |highest, generation| highest.max(*generation)) + 1;
        self.highest_generation.set(next);
        next
    }

    /// P2.4 R23, the update flow. The busy stale primary retires (keeping K, its working threads), the next generation starts with a
    /// foreign file naming every thread a retiring host keeps (I3), and becomes the primary; on any failure the new host is killed, the
    /// old one unretired and the registry restored, and the caller falls back to Phase 1. While it runs, `primary()` is `None` and
    /// requests for threads outside K wait for it (`host_for_thread`).
    pub(super) async fn retire_and_switch(&self, health: &AgentHostHealthResponse, blockers: &str) -> SwitchOutcome {
        let outcome = self.try_switch(health, blockers).await;
        if self.switching.borrow().is_some() {
            self.end_switch(false);
        }
        outcome
    }

    async fn try_switch(&self, health: &AgentHostHealthResponse, blockers: &str) -> SwitchOutcome {
        let Some(request_retire) = &self.opts.adapters.request_retire else { return SwitchOutcome::Unavailable };
        let old_generation = self.primary_generation.get();
        // P2.2: room for one more: the oldest retiring host is ended through the cap path first.
        while self.retiring.borrow().len() >= MAX_RETIRING_HOSTS {
            let oldest = self.retiring.borrow().values().filter(|host| !host.ending.get()).min_by_key(|host| host.retiring_since).cloned();
            // Every one is already being ended (a kill not confirmed): no room now; Phase 1 meanwhile.
            let Some(oldest) = oldest else { return SwitchOutcome::Unavailable };
            self.end_retiring_host(&oldest, EndCause::Limit).await;
            // …or this one's exit could not be confirmed: its chats stay there, and so does it.
            if self.still_retiring(&oldest) {
                return SwitchOutcome::Unavailable;
            }
        }
        *self.switching.borrow_mut() = Some(Deferred::new());
        *self.retire_answer.borrow_mut() = Some(Deferred::new());
        self.set_state(AgentHostState::Starting, Some("updating the agent host".into()));
        // I2: an adoption already sent to this host lands (or fails) before it decides what it keeps.
        let in_flight: Vec<_> = self.adopt_requests.borrow().values().cloned().collect();
        rt::promise::all_settled(in_flight).await;
        let keep = match request_retire(old_generation).await {
            Ok(keep) => keep,
            Err(error) => {
                // A retire that landed but whose answer was lost is undone, so the host serves again.
                if !self.unretire(old_generation).await {
                    return self.switch_restarts(health, "its /retire failed and it could not be unretired");
                }
                return self.switch_fell_back(health, "its /retire failed", Some(&error));
            }
        };
        let Some(keep) = keep else { return self.switch_fell_back(health, "it predates /retire", None) };
        if keep.is_empty() {
            // Nothing runs any more: today's restart.
            self.end_switch(false);
            self.set_state(AgentHostState::Healthy, None);
            return SwitchOutcome::Drained;
        }
        let generation = self.next_generation();
        let since = self.now();
        let kept: IndexSet<String> = keep.iter().cloned().collect();
        *self.switch_keeps.borrow_mut() =
            Some(SwitchKeeps { generation: old_generation, thread_ids: kept.clone(), since, starting: generation });
        // Requests for K that waited on the switch go to the old host now (`host_for_thread`).
        self.settle_retire_answer();
        // I1/I4: an adoption of a kept thread still waiting (in backoff) must never reach the new primary while the old host runs it;
        // its release starts a fresh one.
        for thread_id in &keep {
            self.cancel_adoption(thread_id);
        }
        self.log(&format!(
            "agent host update: generation {old_generation} retires keeping {} working chat(s) ({blockers}); starting generation {generation}",
            keep.len()
        ));
        // I5: the registry names both before the spawn.
        self.registry_in_use.set(true);
        let mut failure = None;
        let mut ready = ProbeOutcome::Unreachable;
        if self.persist_registry().await {
            match self.spawn(generation, true).await {
                Ok(()) => ready = self.probe_until_ready(generation).await,
                Err(error) => failure = Some(error),
            }
        } else {
            failure = Some(Error::new("the agent host registry could not be written"));
        }
        let ProbeOutcome::Healthy { health: ready } = ready else {
            let why = format!("generation {generation} never became ready");
            // I1: the new host may have booted far enough to own every chat the old one released; the old one takes them back only once
            // it is confirmed gone.
            if self.kill_host(generation).await {
                return self.undo_switch(health, old_generation, generation, &why, failure.as_ref()).await;
            }
            let reason = format!("agent host generation {generation}, started by an update that failed, could not be confirmed stopped");
            let undo = {
                let (me, health) = (self.me.clone(), health.clone());
                move || -> rt::LocalBoxFuture<'static, ()> {
                    let (me, health, why, failure) = (me.upgrade(), health.clone(), why.clone(), failure.clone());
                    Box::pin(async move {
                        let Some(me) = me else { return };
                        if me.undo_switch(&health, old_generation, generation, &why, failure.as_ref()).await == SwitchOutcome::Restart {
                            me.drain_and_restart(true).await;
                        }
                    })
                }
            };
            self.note_unstoppable(generation, reason.clone(), Some(Rc::new(undo)));
            // The old host keeps serving K (`switch_keeps`); everything else waits for the kill.
            self.end_switch(true);
            self.set_state(AgentHostState::Error, Some(format!("{reason}; chats outside the update are unavailable until it is")));
            return SwitchOutcome::Blocked;
        };
        // Promote. The old primary keeps K until each is idle; the new one serves everything else.
        self.add_retiring_host(old_generation, Some(health.clone()), kept, since);
        self.primary_generation.set(generation);
        *self.health.borrow_mut() = None;
        *self.last_drain_deferral.borrow_mut() = None;
        *self.goal_hold.borrow_mut() = None;
        self.background_ended_at.borrow_mut().clear();
        self.last_background_threads.borrow_mut().clear();
        self.end_switch(false);
        self.adopt(&ready);
        // I5: persisted right after the promotion.
        self.persist_registry().await;
        self.log(&format!(
            "agent host updated: generation {generation} ({}) is primary; generation {old_generation} finishes {} chat(s)",
            describe_host(&ready),
            keep.len()
        ));
        self.schedule_retiring_poll();
        SwitchOutcome::Switched
    }

    /// Settle the switch (`switching`), keeping what the old primary keeps only when asked.
    fn end_switch(&self, keep_keeps: bool) {
        let switching = self.switching.borrow_mut().take();
        if !keep_keeps {
            *self.switch_keeps.borrow_mut() = None;
        }
        if let Some(switching) = switching {
            switching.resolve(());
        }
        self.settle_retire_answer();
    }

    fn settle_retire_answer(&self) {
        let answer = self.retire_answer.borrow_mut().take();
        if let Some(answer) = answer {
            answer.resolve(());
        }
    }

    /// A failed update's replacement is confirmed gone: drop its files, give the old host back what it released (P2.3 R21) and fall back
    /// to Phase 1, or, when it cannot be unretired, restart it.
    async fn undo_switch(
        &self,
        health: &AgentHostHealthResponse,
        old_generation: i64,
        generation: i64,
        why: &str,
        failure: Option<&Error>,
    ) -> SwitchOutcome {
        self.remove_host_files(generation).await;
        *self.switch_keeps.borrow_mut() = None;
        let unretired = self.unretire(old_generation).await;
        self.persist_registry().await;
        if !unretired {
            return self.switch_restarts(health, &format!("{why}, and the old host could not be unretired"));
        }
        self.switch_fell_back(health, why, failure)
    }

    /// The update did not happen and the old host serves everything again: Phase 1 for it (P2.6).
    fn switch_fell_back(&self, health: &AgentHostHealthResponse, why: &str, error: Option<&Error>) -> SwitchOutcome {
        let error = error.map(|error| format!(" {error:?}")).unwrap_or_default();
        self.warn(&format!("agent host update could not retire the old host ({why}); restarting it once drained instead{error}"));
        *self.phase2_refused_instance.borrow_mut() = Some(health.host_instance_id.clone());
        self.end_switch(false);
        self.set_state(AgentHostState::Healthy, None);
        SwitchOutcome::Unavailable
    }

    /// The old host stays retired: it is never reported as a healthy primary; the caller restarts it.
    fn switch_restarts(&self, health: &AgentHostHealthResponse, why: &str) -> SwitchOutcome {
        self.error(&format!("agent host update failed ({why}); restarting the agent host — working chats are resumed on the new one"));
        *self.phase2_refused_instance.borrow_mut() = Some(health.host_instance_id.clone());
        self.end_switch(false);
        SwitchOutcome::Restart
    }

    /// P2.3 R21, retried a few times. False when the host still refuses (or cannot be reached).
    async fn unretire(&self, generation: i64) -> bool {
        let Some(request) = &self.opts.adapters.request_unretire else { return true };
        let mut attempt = 1;
        loop {
            let Err(error) = request(generation).await else { return true };
            self.warn(&format!("agent host {generation} could not be unretired (attempt {attempt}/{UNRETIRE_ATTEMPTS}) {error:?}"));
            if attempt >= UNRETIRE_ATTEMPTS {
                return false;
            }
            attempt += 1;
            (self.opts.adapters.sleep)(UNRETIRE_RETRY_MS).await;
        }
    }

    /// I1: `generation`'s kill could not be confirmed: it is killed again from [`HOST_KILL_RETRY_MS`] on.
    pub(super) fn note_unstoppable(
        &self,
        generation: i64,
        reason: String,
        on_gone: Option<Rc<dyn Fn() -> rt::LocalBoxFuture<'static, ()>>>,
    ) {
        let next_kill_at = std::cell::Cell::new(self.now() + HOST_KILL_RETRY_MS);
        self.unstoppable.borrow_mut().insert(generation, Rc::new(UnstoppableHost { reason, next_kill_at, on_gone }));
    }

    /// I1: kill each host whose kill could not be confirmed again (when due, or at once when `now`) and run what its confirmed death
    /// unblocks. Once none is left and no primary serves, the primary boots as on a fresh start.
    pub(super) async fn retry_unstoppable(&self, now: bool) {
        let hosts: Vec<_> = self.unstoppable.borrow().iter().map(|(generation, host)| (*generation, host.clone())).collect();
        for (generation, host) in hosts {
            if !now && self.now() < host.next_kill_at.get() {
                continue;
            }
            if !self.kill_host(generation).await {
                host.next_kill_at.set(self.now() + HOST_KILL_RETRY_MS);
                continue;
            }
            self.unstoppable.borrow_mut().shift_remove(&generation);
            self.log(&format!("agent host {generation} is confirmed stopped"));
            match &host.on_gone {
                Some(on_gone) => on_gone().await,
                None => self.remove_host_files(generation).await,
            }
        }
        if self.unstoppable.borrow().is_empty() && self.switch_keeps.borrow().is_none() && !self.is_healthy() {
            self.boot_primary().await;
        }
    }

    /// Why nothing may be spawned (I1), or `None`.
    pub(super) fn unstoppable_reason(&self) -> Option<String> {
        let reasons: Vec<String> = self.unstoppable.borrow().values().map(|host| host.reason.clone()).collect();
        (!reasons.is_empty()).then(|| reasons.join("; "))
    }

    /// Poll every retiring host each [`RETIRING_HOST_POLL_MS`] while there is one.
    pub(super) fn schedule_retiring_poll(&self) {
        let idle = self.cancel_retiring_poll.borrow().is_none() && !self.retiring.borrow().is_empty();
        if self.halted.get() || !self.supervising.get() || !idle {
            return;
        }
        let me = self.me.clone();
        let cancel = self.set_timer(RETIRING_HOST_POLL_MS, move || {
            let Some(me) = me.upgrade() else { return };
            // Held while the poll runs, so a health tick cannot start a second loop.
            *me.cancel_retiring_poll.borrow_mut() = Some(Rc::new(|| {}));
            rt::spawn(async move {
                let poll = {
                    let me = me.clone();
                    me.clone().transition(async move {
                        me.poll_retiring_hosts().await;
                        Ok(())
                    })
                };
                if let Err(error) = poll.await {
                    me.error(&format!("retiring agent host poll failed {error:?}"));
                }
                *me.cancel_retiring_poll.borrow_mut() = None;
                me.schedule_retiring_poll();
            })
            .detach();
        });
        *self.cancel_retiring_poll.borrow_mut() = Some(cancel);
    }

    /// One round over the retiring hosts (R26–R28, R30): adopt what each released, end one that owns nothing or reached the cap, and take
    /// over the threads of one that died.
    async fn poll_retiring_hosts(&self) {
        let hosts: Vec<_> = self.retiring.borrow().values().cloned().collect();
        for host in hosts {
            if host.ending.get() {
                // Being ended, its exit not confirmed (I1): killed again when due; its chats stay there.
                if host.kill_unconfirmed_since.get().is_some() && self.now() >= host.next_kill_at.get() {
                    self.forget_retiring_host(&host).await;
                }
                continue;
            }
            let probed = self.probe(host.generation).await;
            let now = self.now();
            if let ProbeOutcome::Healthy { health } = probed {
                if health.protocol_version != AGENT_HOST_PROTOCOL_VERSION {
                    // P2.6: a protocol change is a hard restart: the daemon cannot route to that host.
                    self.end_retiring_host(&host, EndCause::Protocol).await;
                    continue;
                }
                self.apply_retiring_health(&host, health).await;
                if host.owned.borrow().is_empty() {
                    self.end_retiring_host(&host, EndCause::Drained).await;
                    continue;
                }
            } else {
                if !self.host_process_alive(host.generation).await {
                    self.retiring_host_gone(&host, "its process exited").await;
                    continue;
                }
                let first_miss_at = host.first_miss_at.get().unwrap_or(now);
                host.first_miss_at.set(Some(first_miss_at));
                if now - first_miss_at >= RETIRING_HOST_UNRESPONSIVE_MS {
                    let seconds = rt::num::round_i64((now - first_miss_at) as f64 / 1000.0);
                    self.retiring_host_gone(&host, &format!("it has not answered for {seconds} s")).await;
                    continue;
                }
            }
            if now - host.retiring_since >= AGENT_HOST_RETIRE_MAX_MS {
                self.end_retiring_host(&host, EndCause::Cap).await;
            }
        }
    }

    /// A fresh `/health` of a retiring host: every thread missing from its owned set was released.
    async fn apply_retiring_health(&self, host: &Rc<RetiringHost>, health: AgentHostHealthResponse) {
        let owned: Option<IndexSet<String>> = health.owned_thread_ids.as_ref().map(|ids| ids.iter().cloned().collect());
        *host.health.borrow_mut() = Some(health);
        host.first_miss_at.set(None);
        let Some(owned) = owned else { return };
        let released: Vec<String> = host.owned.borrow().iter().filter(|thread_id| !owned.contains(*thread_id)).cloned().collect();
        if !released.is_empty() {
            self.release_threads(host, &released).await;
        }
    }

    /// Re-read every retiring host's owned set now (a 409 said ours is stale). Never fails.
    async fn refresh_retiring_ownership(&self) {
        let hosts: Vec<_> = self.retiring.borrow().values().cloned().collect();
        let reads = hosts.into_iter().map(|host| {
            let me = self.rc();
            async move {
                if host.ending.get() {
                    return;
                }
                if let ProbeOutcome::Healthy { health } = me.probe(host.generation).await
                    && me.still_retiring(&host)
                {
                    me.apply_retiring_health(&host, health).await;
                }
            }
        });
        rt::promise::all_settled(reads).await;
    }

    /// Whether `host` is still the retiring host of its generation.
    fn still_retiring(&self, host: &Rc<RetiringHost>) -> bool {
        self.retiring.borrow().get(&host.generation).is_some_and(|current| Rc::ptr_eq(current, host))
    }

    /// R26: `host` no longer owns these: the primary adopts each.
    async fn release_threads(&self, host: &Rc<RetiringHost>, thread_ids: &[String]) {
        for thread_id in thread_ids {
            // The owner changes and the adoption is registered in the same tick: no request routes in between. In this order, so the
            // adoption's own check sees no retiring owner.
            host.owned.borrow_mut().shift_remove(thread_id);
            self.start_adoption(thread_id);
        }
        self.log(&format!("agent host {} released {} chat(s); the current host adopts them", host.generation, thread_ids.len()));
        self.persist_registry().await;
    }

    /// R26: adopt `thread_id` on the primary, retried with backoff until it is, never dropped. It stays in the registry's
    /// `pendingAdoptions` until then (I5): the caller persists the registry after registering it, and its completion persists it again.
    pub(super) fn start_adoption(&self, thread_id: &str) {
        if self.adoptions.borrow().contains_key(thread_id) || self.opts.adapters.request_adopt.is_none() {
            return;
        }
        self.pending_adoption_ids.borrow_mut().insert(thread_id.to_owned());
        let token = self.next_adoption_token.get();
        self.next_adoption_token.set(token + 1);
        self.adoption_tokens.borrow_mut().insert(thread_id.to_owned(), token);
        let (me, id) = (self.rc(), thread_id.to_owned());
        let run = rt::spawn(async move {
            let outcome = me.adopt_until_done(&id, token).await;
            // Never inside the caller: `adoptions` must hold this run before it can be taken off.
            rt::promise::tick().await;
            // A cancelled run (`cancel_adoption`) touches nothing: a later one may own the entries.
            if !me.adoption_is_current(&id, token) {
                return;
            }
            if outcome != AdoptionEnd::Halted {
                me.pending_adoption_ids.borrow_mut().shift_remove(&id);
                me.adopt_failures.borrow_mut().shift_remove(&id);
                me.persist_registry().await;
            }
            if me.adoption_is_current(&id, token) {
                me.adoptions.borrow_mut().shift_remove(&id);
                me.adoption_tokens.borrow_mut().shift_remove(&id);
            }
        });
        self.adoptions.borrow_mut().insert(thread_id.to_owned(), run);
    }

    fn adoption_is_current(&self, thread_id: &str, token: u64) -> bool {
        self.adoption_tokens.borrow().get(thread_id) == Some(&token)
    }

    /// I1/I4: `thread_id` belongs to a retiring host again (its `/retire` kept it): an adoption of it still waiting (in backoff, say)
    /// must never reach the primary. Its entries go; a later release starts a fresh one.
    fn cancel_adoption(&self, thread_id: &str) {
        if self.adoption_tokens.borrow_mut().shift_remove(thread_id).is_none() {
            return;
        }
        let run = self.adoptions.borrow_mut().shift_remove(thread_id);
        if let Some(run) = run {
            run.detach();
        }
        self.pending_adoption_ids.borrow_mut().shift_remove(thread_id);
        self.adopt_failures.borrow_mut().shift_remove(thread_id);
    }

    async fn adopt_until_done(&self, thread_id: &str, token: u64) -> AdoptionEnd {
        let Some(request) = &self.opts.adapters.request_adopt else { return AdoptionEnd::Halted };
        let mut backoff = ADOPT_RETRY_BASE_MS;
        while !self.halted.get() {
            let switching = self.switching.borrow().as_ref().map(Deferred::promise);
            if let Some(switching) = switching {
                switching.await;
            }
            if !self.adoption_is_current(thread_id, token) {
                return AdoptionEnd::Halted;
            }
            // Checked at every attempt, as boot does: an attempt that sleeps through a switch must not take a thread the old primary
            // kept, nor one a retiring host still lists.
            if self.retiring_owner_of(thread_id).is_some() || self.switch_keeps_thread(thread_id) {
                return AdoptionEnd::Owned;
            }
            if let Some(primary) = self.primary() {
                let sent = rt::spawn(request(primary.generation, thread_id.to_owned()));
                self.adopt_requests.borrow_mut().insert(token, sent.clone());
                let outcome = sent.await;
                self.adopt_requests.borrow_mut().shift_remove(&token);
                match outcome {
                    Ok(outcome) => {
                        if outcome == super::AdoptOutcome::Adopted {
                            self.log(&format!("agent host {} adopted chat {thread_id}", primary.generation));
                        }
                        return AdoptionEnd::Adopted;
                    }
                    Err(error) => {
                        if self.adoption_is_current(thread_id, token) {
                            self.note_adopt_failure(thread_id, primary.generation, &error);
                        }
                    }
                }
            }
            self.delay(backoff).await;
            backoff = ADOPT_RETRY_MAX_MS.min(backoff * 2);
        }
        AdoptionEnd::Halted
    }

    /// One failed adoption: logged; reported (`stuck_adoptions`) once it keeps failing.
    fn note_adopt_failure(&self, thread_id: &str, generation: i64, error: &Error) {
        let now = self.now();
        let attempts = {
            let mut failures = self.adopt_failures.borrow_mut();
            let failure = failures.entry(thread_id.to_owned()).or_insert(AdoptionFailure { attempts: 0, since: now, error: None });
            failure.attempts += 1;
            failure.error = Some(error.message().to_owned());
            failure.attempts
        };
        if attempts == ADOPT_ATTEMPTS_BEFORE_REPORTING {
            self.error(&format!(
                "agent host {generation} has failed to adopt chat {thread_id} {attempts} times; it is unreachable until it does — still retrying {error:?}"
            ));
        } else {
            self.warn(&format!("agent host {generation} could not adopt chat {thread_id} (attempt {attempts}); retrying {error:?}"));
        }
    }

    /// End a retiring host (R27, R30, `restart_now`): `/stop` (which marks what it cuts for continuation; nothing when it owns nothing),
    /// wait for its process to exit, then forget it: the primary adopts what it still owned.
    pub(super) async fn end_retiring_host(&self, host: &Rc<RetiringHost>, why: EndCause) {
        if host.ending.get() || !self.still_retiring(host) {
            return;
        }
        host.ending.set(true);
        let generation = host.generation;
        if why == EndCause::Drained {
            self.log(&format!("agent host {generation} finished its last chat; stopping it"));
        } else {
            let cause = match why {
                EndCause::Cap => format!("it retired {} h ago", AGENT_HOST_RETIRE_MAX_MS / 3_600_000),
                EndCause::Limit => format!("more than {MAX_RETIRING_HOSTS} hosts would be retiring"),
                EndCause::Protocol => {
                    let speaks = host.health.borrow().as_ref().map_or("unknown".to_owned(), |health| health.protocol_version.to_string());
                    format!("it speaks agent host protocol {speaks}, this daemon {AGENT_HOST_PROTOCOL_VERSION}")
                }
                EndCause::Restart | EndCause::Drained => "a restart was asked for".to_owned(),
            };
            let chats = host.owned.borrow().len();
            self.warn(&format!("ending agent host {generation} ({cause}): its {chats} chat(s) are interrupted and resumed on the current host"));
        }
        // I5: what it owns is on disk before the stop: a daemon that dies from here adopts it at boot.
        self.persist_registry().await;
        if let Err(error) = (self.opts.adapters.request_stop)(generation).await {
            self.warn(&format!("agent host {generation} stop request failed; killing it {error:?}"));
        }
        self.await_host_exit(generation, HOST_EXIT_GRACE_MS).await;
        self.forget_retiring_host(host).await;
    }

    /// R28: a retiring host died or stopped answering: its last-known threads move to the primary.
    async fn retiring_host_gone(&self, host: &Rc<RetiringHost>, reason: &str) {
        if host.ending.replace(true) {
            return;
        }
        let (generation, chats) = (host.generation, host.owned.borrow().len());
        self.warn(&format!("retiring agent host {generation} is gone ({reason}); the current host adopts its {chats} chat(s)"));
        self.forget_retiring_host(host).await;
    }

    pub(super) async fn forget_retiring_host(&self, host: &Rc<RetiringHost>) {
        let generation = host.generation;
        if !self.kill_host(generation).await {
            // I1: a host that may still run keeps its chats: it may still be writing them. It stays listed (and in every foreign file);
            // the poll kills it again.
            let now = self.now();
            if host.kill_unconfirmed_since.get().is_none() {
                host.kill_unconfirmed_since.set(Some(now));
                let chats = host.owned.borrow().len();
                self.error(&format!("retiring agent host {generation} could not be confirmed stopped; its {chats} chat(s) stay on it until it is"));
            }
            host.next_kill_at.set(now + HOST_KILL_RETRY_MS);
            return;
        }
        // The host leaves the set and each adoption is registered in the same tick (I2), in this order, so the adoption's own check sees
        // no retiring owner. Its process is gone, so none of its provider sessions is resumed twice (I4).
        self.retiring.borrow_mut().shift_remove(&generation);
        let owned = host.owned.borrow().clone();
        for thread_id in &owned {
            self.start_adoption(thread_id);
        }
        self.remove_host_files(generation).await;
        self.persist_registry().await;
    }
}
