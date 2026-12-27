//! The registry as the supervisor writes it, and the boot from what a previous daemon left (`supervisor.ts`, spec 2026-11-01 P2.2,
//! P2.4 R29).
use super::drain::restart_blockers;
use super::process::HOST_EXIT_GRACE_MS;
use super::updates::EndCause;
use super::{AgentHostSupervisor, ProbeOutcome, RetiringHost, SupervisorTmux, code_stamp_of, describe_host, sorted};
use crate::agent_chat::host_registry::{
    HostRegistryFile, HostRegistryUnreadableError, highest_recorded_generation, read_host_registry, write_host_registry,
};
use indexmap::IndexSet;
use orq_agent_host_support_1::agent_host::host_protocol::{
    AGENT_HOST_PROTOCOL_VERSION, AGENT_HOST_RETIRE_MAX_MS, AgentHostHealthResponse, agent_host_service_session,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentHostRetiringStatus, AgentHostRetiringThread};
use orq_config_3::config_pkg::{AgentHostRegistryEntry, AgentHostRole, agent_host_registry_path};
use rt::Promise;
use rt::date::iso;
use serde_json::Map;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

impl AgentHostSupervisor {
    /// Write the registry as the supervisor sees it now (P2.2, I5), keeping what it does not manage. A no-op before the registry is in
    /// play. Resolves false when the write failed (logged).
    pub(super) fn persist_registry(&self) -> Promise<bool> {
        if !self.registry_in_use.get() {
            return Promise::resolved(true);
        }
        let (me, previous) = (self.rc(), self.registry_writes.borrow().clone());
        let write = rt::spawn(async move {
            // Each write is of the state at its turn, never of the state at the call.
            rt::promise::tick().await;
            previous.await;
            let registry = me.registry_now();
            match write_host_registry(&agent_host_registry_path(&me.opts.appdir), &registry).await {
                Ok(()) => true,
                Err(error) => {
                    me.error(&format!("could not write the agent host registry {error:?}"));
                    false
                }
            }
        });
        let written = write.clone();
        *self.registry_writes.borrow_mut() = rt::spawn(async move {
            written.await;
        });
        write
    }

    fn registry_now(&self) -> HostRegistryFile {
        let kept = self.registry_kept.borrow();
        let entry = |generation: i64, role: AgentHostRole, retiring: Option<(i64, &IndexSet<String>)>| {
            let recorded = kept.entries.iter().find(|entry| entry.generation == generation);
            let mut extra = recorded.map(|entry| entry.extra.clone()).unwrap_or_default();
            // For a reader's eyes; every name derives from the generation.
            extra.insert("socket".into(), self.socket_path_of(generation).into());
            extra.insert("tokenPath".into(), self.token_path_of(generation).into());
            extra.insert("tmuxSession".into(), agent_host_service_session(generation).into());
            AgentHostRegistryEntry {
                generation,
                role,
                retiring_since: retiring.map(|(since, _)| Some(iso(since))),
                owned_thread_ids: retiring.map(|(_, owned)| sorted(owned)),
                extra,
                // `{ ...kept, generation, ...fields }`: `kept` is without the three keys of `fields`.
                key_order: recorded
                    .map(|entry| entry.key_order.without(&["role", "retiringSince", "ownedThreadIds"]))
                    .unwrap_or_default(),
            }
        };
        let primary = self.primary_generation.get();
        let keeps = self.switch_keeps.borrow();
        let mut entries = match keeps.as_ref().filter(|keeps| keeps.generation == primary) {
            Some(keeps) => vec![
                entry(keeps.generation, AgentHostRole::Retiring, Some((keeps.since, &keeps.thread_ids))),
                entry(keeps.starting, AgentHostRole::Starting, None),
            ],
            None => vec![entry(primary, AgentHostRole::Primary, None)],
        };
        for host in self.retiring.borrow().values() {
            entries.push(entry(host.generation, AgentHostRole::Retiring, Some((host.retiring_since, &host.owned.borrow()))));
        }
        HostRegistryFile {
            entries,
            unparsed: kept.unparsed.clone(),
            extra: kept.extra.clone(),
            pending_adoptions: Some(self.pending_adoption_ids.borrow().iter().cloned().collect()),
        }
    }

    /// The registry a previous daemon left, or `None` for the single-host layout. The flag: it exists but cannot be read, or names hosts
    /// this daemon cannot parse, so it may not list every live host.
    pub(super) async fn load_registry(&self) -> rt::Result<(Option<HostRegistryFile>, bool)> {
        match read_host_registry(&agent_host_registry_path(&self.opts.appdir)).await {
            Ok(registry) => {
                let unread = registry.as_ref().map_or(0, |registry| registry.unparsed.len());
                if unread > 0 {
                    self.warn(&format!("the agent host registry names {unread} host record(s) this daemon cannot read"));
                }
                Ok((registry, unread > 0))
            }
            Err(error) if error.is::<HostRegistryUnreadableError>() => {
                self.error(&format!(
                    "the agent host registry is unreadable; accounting for the live agent hosts from their own health {error:?}"
                ));
                Ok((None, true))
            }
            Err(error) => Err(error),
        }
    }

    /// I1, a registry that may not list every live host: each live host session it does not name is accounted for from the host's own
    /// `/health` (its generation, whether it retires, what it owns) and added as an entry. The completed registry; `None` when only a
    /// plain generation 0 lives (the single-host layout); or why a live host cannot be accounted for (it does not answer, or tmux cannot
    /// list the sessions), in which case nothing may boot.
    pub(super) async fn account_for_live_hosts(&self, registry: Option<HostRegistryFile>) -> Result<Option<HostRegistryFile>, String> {
        // Direct hosts are daemon children: none outlives the daemon that started it (P2.2).
        let Some(tmux) = &self.opts.adapters.tmux else { return Ok(registry) };
        let live = live_host_generations(tmux.as_ref(), registry.as_ref())
            .await
            .map_err(|error| format!("tmux cannot list the agent host sessions ({})", error.message()))?;
        let unreadable = registry.is_none();
        let mut completed = registry.unwrap_or_default();
        let recorded: IndexSet<i64> = completed.entries.iter().map(|entry| entry.generation).collect();
        let mut unaccounted: Vec<String> = Vec::new();
        for generation in live {
            if recorded.contains(&generation) {
                continue;
            }
            let health = match self.probe_recorded(generation).await {
                ProbeOutcome::Healthy { health } if health.retiring != Some(true) || health.owned_thread_ids.is_some() => health,
                _ => {
                    unaccounted.push(generation.to_string());
                    continue;
                }
            };
            self.warn(&format!("agent host {generation} is live but not in the registry: {}", describe_host(&health)));
            let retiring = health.retiring == Some(true);
            completed.entries.push(AgentHostRegistryEntry {
                generation,
                role: if retiring { AgentHostRole::Retiring } else { AgentHostRole::Primary },
                retiring_since: retiring.then_some(None),
                owned_thread_ids: health.owned_thread_ids.filter(|_| retiring),
                extra: Map::new(),
                key_order: Default::default(),
            });
        }
        if !unaccounted.is_empty() {
            return Err(format!(
                "agent host generation(s) {} run but the registry does not account for them and they do not answer",
                unaccounted.join(", ")
            ));
        }
        if unreadable && completed.entries.iter().all(|entry| entry.generation == 0 && entry.role == AgentHostRole::Primary) {
            return Ok(None);
        }
        Ok(Some(completed))
    }

    /// Read a recorded generation's token and probe it.
    async fn probe_recorded(&self, generation: i64) -> ProbeOutcome {
        let Some(token) = self.read_token(generation).await else { return ProbeOutcome::Unreachable };
        self.tokens.borrow_mut().insert(generation, token);
        self.probe(generation).await
    }

    /// A recorded host that does not answer: kill whatever is left of it and its files. False when its death could not be confirmed (I1):
    /// it is then `unstoppable`: killed again on the health tick, and nothing that would own its chats is spawned meanwhile.
    async fn discard_host(&self, generation: i64) -> bool {
        if !self.kill_host(generation).await {
            let reason = format!("agent host generation {generation}, recorded but not answering, could not be confirmed stopped");
            self.error(&reason);
            self.note_unstoppable(generation, reason, None);
            return false;
        }
        self.remove_host_files(generation).await;
        true
    }

    /// P2.4 R29: boot from the registry. Every recorded host is probed and adopted in its role:
    ///   - a live `starting` host (the daemon died mid-update, after the spawn) is the primary: it booted with the foreign file of that
    ///     moment; a dead one is discarded;
    ///   - a live retiring host keeps retiring; the threads it released while the daemon was down, and every thread of one that is gone,
    ///     are adopted by the primary;
    ///   - a live primary is adopted as today (stale ⇒ the update flow);
    ///   - a primary that is gone while retiring hosts live is respawned as a NEW generation whose foreign file lists their owned sets;
    ///     with none live it is respawned in place (§3.1).
    pub(super) async fn boot_from_registry(&self, registry: HostRegistryFile) {
        let by_role = |role: AgentHostRole| {
            let mut entries: Vec<AgentHostRegistryEntry> = registry.entries.iter().filter(|entry| entry.role == role).cloned().collect();
            entries.sort_by_key(|entry| std::cmp::Reverse(entry.generation));
            entries
        };
        let now = self.now();
        let mut candidates: Vec<(i64, AgentHostHealthResponse)> = Vec::new();
        for entry in by_role(AgentHostRole::Starting) {
            match self.probe_recorded(entry.generation).await {
                ProbeOutcome::Healthy { health } if health.retiring != Some(true) => candidates.push((entry.generation, health)),
                _ => {
                    self.discard_host(entry.generation).await;
                }
            }
        }
        let mut recorded_primary: Option<i64> = None;
        let mut retiring_entries = by_role(AgentHostRole::Retiring);
        for entry in by_role(AgentHostRole::Primary) {
            match self.probe_recorded(entry.generation).await {
                ProbeOutcome::Healthy { health } if health.retiring == Some(true) => retiring_entries.push(entry),
                ProbeOutcome::Healthy { health } => candidates.push((entry.generation, health)),
                _ if recorded_primary.is_none() => recorded_primary = Some(entry.generation),
                _ => {
                    self.discard_host(entry.generation).await;
                }
            }
        }
        // I5: adoptions a previous daemon started and did not see complete.
        let mut to_adopt: IndexSet<String> = registry.pending_adoptions.iter().flatten().cloned().collect();
        let mut other_protocol: Vec<Rc<RetiringHost>> = Vec::new();
        for entry in retiring_entries {
            let generation = entry.generation;
            let since = entry.retiring_since.flatten().and_then(|since| rt::date::parse_ms(&since)).unwrap_or(now);
            let recorded = entry.owned_thread_ids.unwrap_or_default();
            let probed = match entry.role {
                AgentHostRole::Primary => self.probe(generation).await,
                _ => self.probe_recorded(generation).await,
            };
            match probed {
                ProbeOutcome::Healthy { health } if health.retiring == Some(true) => {
                    let owned: IndexSet<String> = health.owned_thread_ids.as_ref().unwrap_or(&recorded).iter().cloned().collect();
                    // Released while no daemon watched: nobody adopted them yet.
                    to_adopt.extend(recorded.iter().filter(|thread_id| !owned.contains(*thread_id)).cloned());
                    self.log(&format!("retiring agent host {generation} adopted: {}, {} chat(s)", describe_host(&health), owned.len()));
                    let routable = health.protocol_version == AGENT_HOST_PROTOCOL_VERSION;
                    let host = self.add_retiring_host(generation, Some(health), owned, since);
                    // P2.6: one this daemon cannot route to is ended through the cap path once a primary is up.
                    if !routable {
                        other_protocol.push(host);
                    }
                }
                // Unretired, and the daemon died before it recorded that: a primary candidate.
                ProbeOutcome::Healthy { health } => candidates.push((generation, health)),
                _ if self.host_process_alive(generation).await || !self.discard_host(generation).await => {
                    // Alive but silent (busy, or a tmux that cannot tell) or its kill not confirmed: one missed probe is no death (R28).
                    // It keeps its chats; the poll's patience decides.
                    let chats = recorded.len();
                    let host = self.add_retiring_host(generation, None, recorded.into_iter().collect(), since);
                    host.first_miss_at.set(Some(now));
                    self.unstoppable.borrow_mut().shift_remove(&generation);
                    self.warn(&format!("retiring agent host {generation} did not answer; it keeps its {chats} chat(s) for now"));
                }
                _ => {
                    self.warn(&format!("retiring agent host {generation} is gone; the primary adopts its {} chat(s)", recorded.len()));
                    to_adopt.extend(recorded);
                }
            }
        }
        // Pending before any primary is spawned, so its foreign file names them (`host_env`): each is adopted (below), never reconciled at
        // its boot.
        if self.opts.adapters.request_adopt.is_some() {
            let unowned = to_adopt.iter().filter(|thread_id| self.retiring_owner_of(thread_id).is_none()).cloned();
            self.pending_adoption_ids.borrow_mut().extend(unowned);
        }
        let mut candidates = candidates.into_iter();
        let primary = candidates.next();
        let adopted = primary.is_some();
        let retiring = self.retiring.borrow().len();
        if let Some((generation, health)) = primary {
            self.primary_generation.set(generation);
            for (other, health) in candidates {
                self.retire_extra_host(other, health).await;
            }
            if let Some(recorded_primary) = recorded_primary {
                self.discard_host(recorded_primary).await;
            }
            self.adopt(&health);
            self.log(&format!("agent host {generation} adopted as primary: {}", describe_host(&health)));
            if self.is_stale(&health) {
                self.pending_version_restart.set(true);
                self.warn(&format!("{}; updating it", self.stale_reason(&health)));
                self.emit();
            }
        } else if retiring > 0 {
            // Never a host that reconciles every thread while retiring hosts own some (I3).
            if let Some(recorded_primary) = recorded_primary {
                self.discard_host(recorded_primary).await;
            }
            let generation = self.next_generation();
            self.primary_generation.set(generation);
            self.warn(&format!("the primary agent host is gone while {retiring} retiring host(s) live; starting generation {generation}"));
            self.boot_primary().await;
        } else {
            self.primary_generation.set(recorded_primary.unwrap_or(0));
            self.boot_primary().await;
        }
        for thread_id in &to_adopt {
            if self.retiring_owner_of(thread_id).is_none() {
                self.start_adoption(thread_id);
            }
        }
        self.persist_registry().await;
        for host in other_protocol {
            self.end_retiring_host(&host, EndCause::Protocol).await;
        }
        self.schedule_retiring_poll();
        if self.pending_version_restart.get() && adopted {
            self.update_stale_host_at_boot().await;
        }
    }

    pub(super) fn add_retiring_host(
        &self,
        generation: i64,
        health: Option<AgentHostHealthResponse>,
        owned: IndexSet<String>,
        retiring_since: i64,
    ) -> Rc<RetiringHost> {
        let host = Rc::new(RetiringHost {
            generation,
            health: RefCell::new(health),
            owned: RefCell::new(owned),
            retiring_since,
            first_miss_at: Cell::new(None),
            ending: Cell::new(false),
            kill_unconfirmed_since: Cell::new(None),
            next_kill_at: Cell::new(0),
        });
        self.retiring.borrow_mut().insert(generation, host.clone());
        host
    }

    /// A second live host that is not retiring (the daemon died between an unretire and the registry write): it retires now; one that
    /// cannot is stopped (its `/stop` marks what it cuts).
    async fn retire_extra_host(&self, generation: i64, health: AgentHostHealthResponse) {
        let keep = match &self.opts.adapters.request_retire {
            Some(request_retire) => request_retire(generation).await.unwrap_or_else(|error| {
                self.warn(&format!("agent host {generation} could not retire {error:?}"));
                None
            }),
            None => None,
        };
        if let Some(keep) = keep {
            let now = self.now();
            self.add_retiring_host(generation, Some(health), keep.into_iter().collect(), now);
            return;
        }
        self.warn(&format!("stopping agent host {generation}: a second primary"));
        let _ = (self.opts.adapters.request_stop)(generation).await;
        self.await_host_exit(generation, HOST_EXIT_GRACE_MS).await;
        self.discard_host(generation).await;
    }

    /// R31: one retiring host as the Host status page lists it.
    pub(super) fn retiring_status(&self, host: &RetiringHost) -> AgentHostRetiringStatus {
        let health = host.health.borrow();
        let health = health.as_ref();
        let owned = host.owned.borrow();
        let mut blockers = health.map_or_else(Vec::new, |health| {
            let wakes: IndexSet<String> = health.pending_wakes.iter().flatten().map(|wake| wake.thread_id.clone()).collect();
            restart_blockers(health, Some(&[]), &wakes.into_iter().collect::<Vec<_>>())
        });
        blockers.retain(|blocker| owned.contains(&blocker.thread_id));
        let handle_pid = || self.direct_handles.borrow().get(&host.generation).and_then(|handle| handle.pid());
        AgentHostRetiringStatus {
            generation: host.generation,
            host_instance_id: health.map(|health| health.host_instance_id.clone()),
            pid: health.map(|health| health.pid).or_else(handle_pid),
            code_stamp: health.and_then(code_stamp_of).map(str::to_owned),
            retiring_since: Some(iso(host.retiring_since)),
            ends_at: Some(iso(host.retiring_since + AGENT_HOST_RETIRE_MAX_MS)),
            threads: sorted(&*owned).into_iter().map(|thread_id| AgentHostRetiringThread { thread_id, thread_title: None }).collect(),
            blockers,
            stop_unconfirmed_since: host.kill_unconfirmed_since.get().map(iso),
        }
    }
}

/// The generations whose host session is live. Fails when tmux cannot tell.
async fn live_host_generations(tmux: &dyn SupervisorTmux, registry: Option<&HostRegistryFile>) -> rt::Result<Vec<i64>> {
    let base = agent_host_service_session(0);
    if let Some(names) = tmux.list_service_sessions(&base).await? {
        let generation = |name: &String| match name.get(base.len()..)? {
            "" => Some(0),
            suffix => suffix.strip_prefix('-').filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))?.parse().ok(),
        };
        return Ok(names.iter().filter_map(generation).collect());
    }
    let highest = registry.map_or(0, |registry| highest_recorded_generation(registry).max(0));
    let mut generations = Vec::new();
    for generation in 0..=highest {
        if tmux.has_service_session(&agent_host_service_session(generation)).await? {
            generations.push(generation);
        }
    }
    Ok(generations)
}
