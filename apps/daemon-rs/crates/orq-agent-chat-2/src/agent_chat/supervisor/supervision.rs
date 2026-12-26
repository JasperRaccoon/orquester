//! Boot adoption, the health tick, manual restarts and the end of supervision (`supervisor.ts`).
use super::drain::host_has_work;
use super::process::HOST_EXIT_GRACE_MS;
use super::updates::EndCause;
use super::{AgentHostState, AgentHostSupervisor, MAX_RESPAWNS, ProbeOutcome, SupervisorInitOptions, code_stamp_of, describe_host, short_stamp};
use crate::agent_chat::host_registry::highest_recorded_generation;
use orq_agent_host_support_1::agent_host::host_protocol::agent_host_service_session;
use rt::Promise;

/// Exponential backoff base between supervised respawn attempts.
const RESPAWN_BACKOFF_BASE_MS: i64 = 2_000;
const RESPAWN_BACKOFF_MAX_MS: i64 = 60_000;

/// Consecutive unreachable probes before the supervisor kills and respawns.
///
/// One miss is not evidence of death: the probe has a 5 s timeout, and a host whose event loop is busy with a large cold fold or a
/// big `readThread` answers nothing. Restarting on that takes down every live turn (§8: "Restarting the host interrupts live work"),
/// which is precisely what the drain rule exists to avoid. A supervised helper with no in-flight user work could restart on the first
/// miss; the host cannot.
const UNREACHABLE_PROBES_BEFORE_RESTART: i64 = 2;

/// …and more patience when the last good health reported an active turn.
const UNREACHABLE_PROBES_BEFORE_RESTART_BUSY: i64 = 4;

/// 1-minute load average per CPU at or above which a silent host whose process is still alive is treated as starved, not dead. Owner
/// incident 2026-10-07: agent builds and test runs drove the load to ~180 on 12 CPUs, the host missed four 5 s probes, and the restart
/// took down every live turn while the replacement booted on the same saturated box.
const SATURATED_LOAD_PER_CPU: f64 = 2.0;

/// How long a starved-but-alive host is waited for, from the first miss of its streak, before it is restarted anyway: a host that is
/// genuinely wedged while the box happens to be busy still recovers.
const STARVED_HOST_PATIENCE_MS: i64 = 10 * 60_000;

const FOREIGN_SOCKET: &str = "another process owns the agent host socket";

impl AgentHostSupervisor {
    /// Boot adoption: the five cases of §3.1, in order:
    ///   1. probe the socket with the token;
    ///   2. healthy and the same protocol version → adopt;
    ///   3. healthy but a version mismatch → adopt, then drain-restart;
    ///   4. the socket answers but rejects the token → foreign; log, never kill;
    ///   5. nothing answers → spawn, poll READINESS (not just the socket), adopt.
    ///
    /// Queued at the call, awaited or not.
    pub fn init(&self, options: SupervisorInitOptions) -> Promise<rt::Result<()>> {
        let me = self.rc();
        self.transition(async move {
            me.supervising.set(true);
            me.update_after_boot.set(options.update_after_boot);
            let booted = me.boot().await;
            me.update_after_boot.set(false);
            booted
        })
    }

    /// The boot's update of a stale host: now, or queued right after the boot (`update_after_boot`), so `init()` returns with the old
    /// host adopted and serving and the daemon's transports listen at once rather than after the replacement is up (6–9 s on a VPS).
    /// The update is the same [`Self::restart_if_drained`] the health tick runs; a chat request in its gap is answered
    /// HOST_UNAVAILABLE, which clients retry.
    pub(super) async fn update_stale_host_at_boot(&self) {
        if !self.update_after_boot.get() {
            self.restart_if_drained().await;
            return;
        }
        let me = self.rc();
        self.transition(async move {
            if me.supervising.get() {
                me.restart_if_drained().await;
            }
            Ok(())
        })
        .detach();
    }

    /// Host updates (spec 2026-11-01 P2.4 R29): a registry names the hosts a previous daemon left running; without one, the
    /// single-host boot is unchanged. A registry that exists but cannot be read, or names hosts this daemon cannot parse, is completed
    /// from the live hosts' own `/health` first; while a live host cannot be accounted for, nothing boots (I1) and this is tried again
    /// on every health tick.
    async fn boot(&self) -> rt::Result<()> {
        let (mut registry, problem) = self.load_registry().await?;
        if problem {
            registry = match self.account_for_live_hosts(registry).await {
                Ok(accounted) => accounted,
                Err(blocked) => {
                    if self.boot_blocked.borrow().as_deref() != Some(blocked.as_str()) {
                        self.error(&format!("agent host boot blocked: {blocked}; no host is started that could own the chats it runs"));
                    }
                    *self.boot_blocked.borrow_mut() = Some(blocked.clone());
                    self.set_state(AgentHostState::Error, Some(blocked));
                    return Ok(());
                }
            };
        }
        if self.boot_blocked.borrow().is_some() {
            self.log("every live agent host is accounted for; booting");
            *self.boot_blocked.borrow_mut() = None;
        }
        match registry {
            Some(registry) => {
                self.registry_in_use.set(true);
                *self.registry_kept.borrow_mut() = registry.clone();
                self.highest_generation.set(self.highest_generation.get().max(highest_recorded_generation(&registry)));
                self.boot_from_registry(registry).await;
            }
            None => self.boot_primary().await,
        }
        Ok(())
    }

    /// The five §3.1 cases, for the primary's generation.
    pub(super) async fn boot_primary(&self) {
        let primary = self.primary_generation.get();
        let token = self.read_token(primary).await;
        let has_token = token.is_some();
        match token {
            Some(token) => self.tokens.borrow_mut().insert(primary, token),
            None => self.tokens.borrow_mut().shift_remove(&primary),
        };
        let probed = if has_token { self.probe(primary).await } else { ProbeOutcome::Unreachable };
        let tmux = &self.opts.adapters.tmux;
        let session = agent_host_service_session(primary);
        match &probed {
            ProbeOutcome::Healthy { health } => {
                self.adopt(health);
                self.log(&format!("agent host adopted: {}", describe_host(health)));
                if self.is_stale(health) {
                    // Case 3. Adopt now (every in-flight turn keeps running) and hand over as soon as no thread has an active turn or
                    // live background work (a subagent fleet, a background shell).
                    self.pending_version_restart.set(true);
                    self.warn(&format!("{}; restarting once drained", self.stale_reason(health)));
                    self.emit();
                    self.update_stale_host_at_boot().await;
                }
                return;
            }
            ProbeOutcome::Rejected => {
                // Case 4, unless it is demonstrably OURS: a host inside our own tmux service session with a token we can no longer
                // produce (the token file was lost). Ownership is verified by the session name, which a foreign process cannot be in,
                // so restarting it is not "killing a stranger". A tmux that cannot tell: not demonstrably ours, so never killed.
                let owned = match tmux {
                    Some(tmux) => tmux.has_service_session(&session).await.unwrap_or(false),
                    None => false,
                };
                if !owned {
                    self.set_state(AgentHostState::Foreign, Some(FOREIGN_SOCKET.into()));
                    self.error("agent host socket rejected our token and is not ours — not killed, not adopted");
                    return;
                }
                self.warn("our agent host rejected the token (lost token file) — restarting it");
                self.spawn_and_wait(true).await;
                return;
            }
            _ => {}
        }
        // Case 5 (and "answers but unhealthy"): spawn and poll readiness. Kill a leftover service session first so a wedged host cannot
        // hold the socket. A tmux that cannot tell: kill first, as for a leftover.
        let leftover = match tmux {
            Some(tmux) => tmux.has_service_session(&session).await.unwrap_or(true),
            None => false,
        };
        if self.spawn_and_wait(leftover || probed.is_reachable()).await
            && let Some(health) = self.health.borrow().clone()
        {
            self.log(&format!("agent host spawned: {}", describe_host(&health)));
        }
    }

    /// Runtime supervision, driven by the daemon's 15 s unref'd interval. Queued at the call, awaited or not.
    pub fn check_health(&self) -> Promise<rt::Result<()>> {
        // The retiring-host poll keeps itself going; a tick restarts it if anything stopped it.
        self.schedule_retiring_poll();
        let me = self.rc();
        self.transition(async move { me.health_tick().await })
    }

    async fn health_tick(&self) -> rt::Result<()> {
        if !self.supervising.get() {
            return Ok(());
        }
        if self.boot_blocked.borrow().is_some() {
            return self.boot().await;
        }
        if !self.unstoppable.borrow().is_empty() {
            self.retry_unstoppable(false).await;
            // A failed update still waits on its replacement's exit: the old host keeps what it kept, and nothing else is decided (the
            // old primary is retired, not adoptable as primary).
            if self.switch_keeps.borrow().is_some() {
                return Ok(());
            }
        }
        // A replacement can miss the bounded prepared deadline and still finish booting later. `error` used to be terminal, so the
        // daemon kept returning HOST_UNAVAILABLE even after that exact replacement answered healthy; only a daemon restart could make
        // it adoptable again. Keep the respawn cap (do not hammer a genuinely dead host), but continue the cheap health probe so a
        // late-ready process can recover in place.
        if self.state.get() == AgentHostState::Error {
            if let ProbeOutcome::Healthy { health } = self.probe(self.primary_generation.get()).await {
                self.adopt(&health);
            }
            return Ok(());
        }
        if self.state.get() == AgentHostState::Foreign {
            // Re-probe: a foreign listener may have gone away, and then the socket is ours to take. Still rejected ⇒ stay foreign,
            // still never kill.
            match self.probe(self.primary_generation.get()).await {
                ProbeOutcome::Healthy { health } => self.adopt(&health),
                ProbeOutcome::Rejected => {}
                _ => {
                    self.spawn_and_wait(false).await;
                }
            }
            return Ok(());
        }

        match self.probe(self.primary_generation.get()).await {
            ProbeOutcome::Healthy { health } => {
                let previous = self.health.borrow().as_ref().map(|health| health.host_instance_id.clone());
                self.adopt(&health);
                if let Some(previous) = previous.filter(|previous| !previous.is_empty() && *previous != health.host_instance_id) {
                    // §8: a restarted host is not a reconnect. Subscribers re-read.
                    self.log(&format!("agent host instance changed {previous} -> {}", health.host_instance_id));
                }
                if self.is_stale(&health) {
                    self.pending_version_restart.set(true);
                }
                if self.pending_version_restart.get() {
                    self.restart_if_drained().await;
                } else {
                    // A hand-over the replacement could not take yet is asked again.
                    self.resume_legacy_goal_sessions().await;
                }
            }
            ProbeOutcome::Rejected => self.set_state(AgentHostState::Foreign, Some(FOREIGN_SOCKET.into())),
            _ => self.host_missed_a_probe().await,
        }
        Ok(())
    }

    /// A host whose event loop is blocked past the 5 s probe timeout (a large cold fold, a big `readThread`, the box under load) looks
    /// exactly like a dead one. Killing it on the FIRST miss takes down every live chat turn. Require consecutive misses, and never
    /// count a miss while the last good health reported an active turn or live background work: that is positive evidence the host had
    /// work, so give it the full window.
    async fn host_missed_a_probe(&self) {
        if self.missed_probes.get() == 0 {
            self.first_miss_at.set(self.now());
        }
        let missed = self.missed_probes.get() + 1;
        self.missed_probes.set(missed);
        let busy = self.health.borrow().as_ref().is_some_and(|health| host_has_work(health, self.daemon_background_work().as_deref()));
        let required = if busy { UNREACHABLE_PROBES_BEFORE_RESTART_BUSY } else { UNREACHABLE_PROBES_BEFORE_RESTART };
        if missed < required {
            self.warn(&format!("agent host did not answer ({missed}/{required}); not restarting yet"));
            return;
        }

        // A host that is alive but starved of CPU answers late, not never; a restart would only boot its replacement into the same
        // contention.
        let load = self.load_per_cpu();
        if load >= SATURATED_LOAD_PER_CPU
            && self.now() - self.first_miss_at.get() < STARVED_HOST_PATIENCE_MS
            && self.host_process_alive(self.primary_generation.get()).await
        {
            self.warn(&format!(
                "agent host did not answer ({missed}/{required}), but its process is alive and the system is saturated (load {} per CPU); not restarting a starved host",
                rt::num::to_fixed(load, 1)
            ));
            return;
        }

        if self.now() < self.next_respawn_at.get() {
            return; // still backing off
        }
        let attempt = self.respawn_attempts.get() + 1;
        self.respawn_attempts.set(attempt);
        self.warn(&format!("agent host did not answer ({missed}/{required}); restarting it (attempt {attempt}/{MAX_RESPAWNS})"));
        let ready = self.spawn_and_wait(true).await;
        self.next_respawn_at.set(self.now() + backoff_ms(self.respawn_attempts.get()));
        if ready {
            return;
        }
        let attempts = self.respawn_attempts.get();
        if attempts >= MAX_RESPAWNS {
            self.set_state(AgentHostState::Error, Some("agent host down".into()));
            self.error(&format!("agent host failed to start after {attempts} attempts"));
        }
    }

    /// `load_per_cpu`; an absent reader or a number that is none reads as idle.
    fn load_per_cpu(&self) -> f64 {
        self.opts.adapters.load_per_cpu.as_ref().map(|load| load()).filter(|load| load.is_finite()).unwrap_or(0.0)
    }

    /// The §6.3 `POST /api/agent-host/stop`: ask the host to write continuation markers and drain, then restart it. The new
    /// instance id, or `None` when the replacement never reached readiness. Queued at the call, awaited or not.
    ///
    /// It never asks for an agent goals §5.7 hold: a manual stop restarts at once, and the host's `/stop` writes the §5.5 resume
    /// marks that carry a continuing goal across it.
    ///
    /// Host updates (spec 2026-11-01 P2.4 R30): with hosts retiring, it ends each of them at once, as the retirement cap would, and
    /// restarts the primary only when it is stale or not healthy: first, so the threads it adopts land on the new one.
    pub fn restart_now(&self) -> Promise<rt::Result<Option<String>>> {
        let me = self.rc();
        self.transition(async move {
            // A host that could not be stopped is tried again first; while one is, nothing restarts (I1).
            if !me.unstoppable.borrow().is_empty() {
                me.retry_unstoppable(true).await;
            }
            if me.switch_keeps.borrow().is_some() {
                return Ok(None);
            }
            let retiring: Vec<_> = me.retiring.borrow().values().cloned().collect();
            let stale = me.health.borrow().as_ref().is_some_and(|health| me.is_stale(health));
            if retiring.is_empty() || !me.is_healthy() || stale {
                me.drain_and_restart(false).await;
            }
            for host in retiring {
                if host.kill_unconfirmed_since.get().is_some() {
                    me.forget_retiring_host(&host).await;
                } else {
                    me.end_retiring_host(&host, EndCause::Restart).await;
                }
            }
            let health = me.health.borrow();
            Ok(health.as_ref().map(|health| health.host_instance_id.clone()))
        })
    }

    /// §3.3 + §8. Ask the old host to write every continuation marker and drain, then replace it and hold the prepared deadline on the
    /// replacement.
    ///
    /// *Differs from T3/§8:* T3 starts the replacement, waits for `prepared` and keeps the old version on failure. Both hosts would
    /// have to bind the same socket path here, so a trial-then-commit handover is not expressible; the restart is instead **deferred
    /// until the host is drained** and a replacement that fails to reach readiness latches `error` and is retried with backoff, rather
    /// than silently half-applied.
    pub(super) async fn drain_and_restart(&self, stop_retired: bool) {
        self.clear_grace_timer();
        if let Some(reason) = self.unstoppable_reason() {
            // I1: its replacement could not be started (`spawn_and_wait`), so the host is not stopped.
            self.error(&format!("agent host restart deferred: {reason}"));
            return;
        }
        if self.is_healthy() || stop_retired {
            let primary = self.primary_generation.get();
            if let Err(error) = (self.opts.adapters.request_stop)(primary).await {
                self.warn(&format!("agent host stop request failed; restarting anyway {error:?}"));
            }
            // `/stop` answers as soon as the continuation markers are written; the host's real teardown (server close →
            // `adapter.stopAll()` → orchestrator drain → final head save) then runs asynchronously and needs SECONDS: 2 s per child,
            // sequential over four adapters. Killing the tmux session milliseconds later strands that teardown: the provider children
            // die with the pane before their turns are settled and their tasks closed `stopped`, so the thread reads "running" for work
            // that is already dead; and OpenCode's server is spawned detached, in its own process group, so it SURVIVES the kill
            // holding its port and sessions while the replacement host starts a second one per project. Wait for the PROCESS to exit
            // (the socket closing is the teardown's first step, not its last), bounded by [`HOST_EXIT_GRACE_MS`].
            self.await_host_exit(primary, HOST_EXIT_GRACE_MS).await;
        }
        let previous_code = self.health.borrow().as_ref().and_then(|health| code_stamp_of(health).map(str::to_owned));
        self.pending_version_restart.set(false);
        self.pending_restart_since.set(None);
        if !self.spawn_and_wait(true).await {
            self.set_state(AgentHostState::Error, Some("replacement agent host never reached readiness".into()));
            self.error("agent host restart did not switch: the replacement never became ready");
            return;
        }
        if let Some(health) = &*self.health.borrow() {
            self.log(&format!(
                "agent host restarted: code {} → {}, instance {}, pid {}",
                short_stamp(previous_code.as_deref()),
                short_stamp(code_stamp_of(health)),
                health.host_instance_id,
                health.pid
            ));
        }
        self.resume_legacy_goal_sessions().await;
    }

    /// Daemon shutdown. Under tmux the host is deliberately LEFT RUNNING (the point of §3.1), so this only stops supervising. The
    /// no-tmux direct children are killed: they die with the daemon regardless.
    pub fn stop(&self) {
        self.halted.set(true);
        self.listeners.remove_all();
        self.clear_grace_timer();
        let cancel = self.cancel_retiring_poll.borrow_mut().take();
        if let Some(cancel) = cancel {
            cancel();
        }
        if self.opts.adapters.tmux.is_none() {
            // Every host is a direct child here (P2.2), retiring ones too.
            for handle in self.direct_handles.take().into_values() {
                handle.kill(None);
            }
        }
    }
}

/// Doubles per failed attempt. `attempt` is 0 after a respawn that came up (the adoption cleared the count), which waits half the base.
fn backoff_ms(attempt: i64) -> i64 {
    RESPAWN_BACKOFF_MAX_MS.min((RESPAWN_BACKOFF_BASE_MS << attempt.clamp(0, 30)) / 2)
}
