//! Goals across a deploy (goals §5.5, §5.7): the resumes a handover owes after the gate, and the hold a deploy's drain asks for
//! (orchestrator.ts 8184–8460, 8884–9332).
use super::state::*;
use super::*;
use super::commit::ActivityInput;
use super::continuation::{asks, clock_ms};
use indexmap::IndexSet;
use orq_agent_host_1::agent_host::services::LoadHeadOptions;
use orq_agent_host_boxes_1::agent_host::adapter::{GoalCommandOptions, GoalCommandResult, HostGoalCommand, StopSessionOptions};
use orq_agent_host_orchestration_2::agent_host::orchestration::events::describe_failure;
use orq_agent_host_support_2::agent_host::support::deadline::{
    AGENT_HOST_DEADLINES, DeadlineExceededError, DeadlineOptions, GOAL_HOLD_IDLE_MS, GOAL_HOLD_LEASE_MS, with_deadline,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{GOAL_STATUS_ACTIVITY_KIND, ThreadActivityTone};
use rt::time;
use serde_json::{Map, json};

rt::string_enum! {
    /// Why this host lets go of a held goal ([`Core::release_held_goal`]).
    pub(crate) enum GoalReleaseReason { Lease = "lease", Idle = "idle" }
}

impl Core {
    /// This host is stopping, or `/stop` marked its threads: a resume still owed keeps its mark for the next host.
    pub(crate) fn host_stopping(self: &Rc<Self>) -> bool {
        self.stopped.get() || self.handover_started.get()
    }

    /// Resume every thread in [`Core::goal_resume_pending`], chained on [`Core::goal_resumes`]. Only once the gate is open.
    pub(crate) fn start_goal_resumes(self: &Rc<Self>) {
        if !self.gate_open.get() || self.host_stopping() || self.goal_resume_pending.borrow().is_empty() {
            return;
        }
        // A thread another host serves keeps its place: its resume is owed again after an unretire.
        let thread_ids: Vec<String> =
            self.goal_resume_pending.borrow().iter().filter(|thread_id| !self.ownership.is_foreign(thread_id)).cloned().collect();
        self.goal_resume_pending.borrow_mut().retain(|thread_id| !thread_ids.contains(thread_id));
        if thread_ids.is_empty() {
            return;
        }
        let (core, previous) = (self.clone(), self.goal_resumes.borrow().clone());
        let resumes = rt::spawn(async move {
            previous.await;
            // `setImmediate`: a macrotask later, so the health answer the gate just released goes out first. The first step only leaves this stack.
            rt::promise::after_microtasks(1).await;
            rt::promise::tick().await;
            // Side by side: each resume is bounded by its own session-open deadline, and one wedged provider must not hold every other goal back.
            let resumes = thread_ids.into_iter().map(|thread_id| {
                let core = core.clone();
                async move { core.resume_goal_session(&thread_id).await }
            });
            if let Err(error) = rt::promise::all(resumes).await {
                core.logger.warn("agent-host: the goal resume pass failed", Some((&error).into()));
            }
        });
        self.goal_resumes.replace(resumes);
    }

    /// Goals §5.5, §5.7: bring back the provider session of a thread whose goal was continuing when the previous host stopped, WITHOUT sending a turn: the
    /// provider continues an active goal by itself once its session is back (Codex, §3.2). A goal a deploy HELD is paused, so it is then resumed too
    /// ([`Self::resume_held_goal`]). Both marks are then cleared, success or not; a failure is logged and never retried. Except when a stop cut the resume short
    /// ([`Self::host_stopping`]): both marks are KEPT for the next host, and a session the resume did start is stopped again.
    pub(crate) async fn resume_goal_session(self: &Rc<Self>, thread_id: &str) -> Result<()> {
        // Another host's thread (host updates P2.3 R16) keeps its mark for the host that adopts it.
        if self.host_stopping() || self.ownership.is_foreign(thread_id) {
            return Ok(());
        }
        let runtime = match self.load_runtime(thread_id).await {
            Ok(runtime) => runtime,
            Err(error) => {
                if self.host_stopping() {
                    return Ok(());
                }
                self.logger.warn(&format!("agent-host: could not load {thread_id} to resume its goal"), Some((&error).into()));
                self.clear_goal_resume_mark_on_disk(thread_id).await;
                return Ok(());
            }
        };
        let (core, thread) = (self.clone(), runtime.clone());
        let resume = effect(move || async move {
            // Cleared since (the user's own session stop or goal command, an aborted handover): nothing owed.
            if !thread.resume_goal_after_restart.get() && !thread.goal_held_for_handover.get() {
                return Ok(());
            }
            // Read once: nothing but this effect clears it while it runs; every user action that could lives on this same queue.
            let held_goal = thread.goal_held_for_handover.get();
            let keep_mark = match core.resume_owed_goal(&thread, held_goal).await {
                Ok(keep_mark) => keep_mark,
                // Most likely the stop itself tore the starting child down.
                Err(_) if core.host_stopping() => {
                    core.stop_resumed_session(&thread).await;
                    true
                }
                Err(error) => {
                    core.logger.warn(&format!("agent-host: could not resume {}'s goal session after a restart", thread.id), Some((&error).into()));
                    // The session did not come back, so neither does a held goal: its row promised it would.
                    if held_goal {
                        core.append_goal_resume_failed(&thread).await;
                    }
                    false
                }
            };
            if !keep_mark {
                thread.resume_goal_after_restart.set(false);
                thread.goal_held_for_handover.set(false);
                if !thread.deleted.get() {
                    core.save_head_now(&thread).await;
                }
            }
            Ok(())
        });
        self.run_effect(&runtime, resume).await;
        Ok(())
    }

    /// [`Self::resume_goal_session`]'s work. True when a stop cut it short, so the marks stay for the next host.
    async fn resume_owed_goal(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, held_goal: bool) -> Result<bool> {
        let thread_id = &runtime.id;
        let Some(head) = self.head_of(runtime).filter(|_| !runtime.deleted.get()) else { return Ok(false) };
        // A closed tab's thread is settled, never continued (§3.3).
        if asks(self.options.is_thread_closed.as_ref(), thread_id).await? {
            self.logger.info("agent-host: not resuming the goal of a closed tab", Some(json!({ "threadId": thread_id }).into()));
            return Ok(false);
        }
        if self.persisted_resume_cursor(runtime, &head).is_none() {
            self.logger.warn(&format!("agent-host: {thread_id}'s goal has no resume cursor; not resuming it"), None);
            // A held goal stays paused: its row must stop promising otherwise.
            if held_goal {
                self.append_goal_resume_failed(runtime).await;
            }
            return Ok(false);
        }
        if self.host_stopping() {
            return Ok(true);
        }
        self.ensure_session(runtime, EnsureSessionOptions::default()).await?;
        if self.host_stopping() {
            self.stop_resumed_session(runtime).await;
            return Ok(true);
        }
        if held_goal {
            self.resume_held_goal(runtime, self.adapter(head.adapter).as_ref()).await;
            // The goal may be going again, but the session this starts is the one a stop kills: the next host owes both, and a paused-in-the-fold goal it finds
            // is simply resumed a second time.
            if self.host_stopping() {
                self.stop_resumed_session(runtime).await;
                return Ok(true);
            }
        }
        let mut detail = json!({ "threadId": thread_id });
        if held_goal {
            detail["heldForHandover"] = json!(true);
        }
        self.logger.info("agent-host: resumed a continuing goal's session after a restart", Some(detail.into()));
        Ok(false)
    }

    /// Goals §5.7: resume a goal a deploy held, but ONLY a goal the provider still holds `paused`. The fold cannot say which (it trails the provider), so a fold
    /// reading `paused` or `active` hands the question to the provider (`only_if_paused`), and any other status is the answer already. The hold's row promised
    /// the goal would go on by itself, so a resume that does not happen says so on the timeline (a refusal in the provider's own words), except while the host is
    /// stopping: the next host then owes the resume. Never fails.
    pub(crate) async fn resume_held_goal(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: Option<&Rc<dyn AgentAdapter>>) {
        let thread_id = &runtime.id;
        if !self.held_goal_may_go_on(runtime) {
            let status = runtime.state.borrow().goal.as_ref().and_then(Option::as_ref).map(|goal| json!(goal.status));
            self.logger.info(
                "agent-host: a held goal has ended, blocked or hit a limit; not resuming it",
                Some(json!({ "threadId": thread_id, "status": status }).into()),
            );
            return;
        }
        let Some(adapter) = adapter.filter(|adapter| adapter.methods().goal_command) else { return };
        let asked = adapter.goal_command(thread_id, HostGoalCommand::Resume, GoalCommandOptions { only_if_paused: true, ..Default::default() });
        let deadline = DeadlineOptions::new(format!("goal-resume:{}", adapter.id()), AGENT_HOST_DEADLINES.goal_resume_ms);
        match with_deadline(asked, deadline).await {
            Ok(answer) if answer.not_paused => {
                self.logger.info(
                    "agent-host: the provider does not hold the held goal paused; nothing to resume",
                    Some(json!({ "threadId": thread_id }).into()),
                );
            }
            Ok(answer) if !answer.summary.is_empty() => {
                self.logger.info(
                    "agent-host: the provider did not resume a held goal",
                    Some(json!({ "threadId": thread_id, "answer": answer.summary }).into()),
                );
                if !self.host_stopping() {
                    self.append_goal_hold_row(runtime, &answer.summary).await;
                }
            }
            // An idle point the provider continues from: the goal reads continuing through the grace while its next turn is on its way.
            Ok(_) => runtime.goal_resumed_at.set(Some(clock_ms(self))),
            Err(error) => {
                self.logger.warn(
                    &format!("agent-host: could not resume {thread_id}'s held goal; it stays paused"),
                    Some(json!({ "threadId": thread_id, "error": describe_failure(&error) }).into()),
                );
                if !self.host_stopping() {
                    self.append_goal_resume_failed(runtime).await;
                }
            }
        }
    }

    /// One `goal.status` row with the [`GOAL_HELD_FOR_UPDATE_KEY`] flag. A failure is logged.
    pub(crate) fn append_goal_hold_row(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, summary: &str) -> Promise<()> {
        let mut payload = Map::new();
        payload.insert(GOAL_HELD_FOR_UPDATE_KEY.to_owned(), json!(true));
        let row = ActivityInput {
            kind: GOAL_STATUS_ACTIVITY_KIND.to_owned(),
            tone: Some(ThreadActivityTone::Info),
            summary: summary.to_owned(),
            payload: Some(payload),
            ..Default::default()
        };
        let (core, thread_id, appended) = (self.clone(), runtime.id.clone(), self.append_activity(runtime, row));
        rt::spawn(async move {
            if let Err(error) = appended.await {
                core.logger.warn(&format!("agent-host: could not write a goal hold row on {thread_id}"), Some((&error).into()));
            }
        })
    }

    /// The row that takes back the hold's promise ([`GOAL_RESUME_FAILED_SUMMARY`]).
    pub(crate) fn append_goal_resume_failed(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Promise<()> {
        self.append_goal_hold_row(runtime, GOAL_RESUME_FAILED_SUMMARY)
    }

    /// Take back a session the goal resume started after the host began to stop. The head's session state is left as it was: the kept mark, not the head, is
    /// what the next host acts on. A failure is logged.
    pub(crate) async fn stop_resumed_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        let watchdog = runtime.watchdog.take();
        if let Some(watchdog) = watchdog {
            watchdog.stop();
        }
        runtime.bound.replace(None);
        self.release_provider_threads(&runtime.id);
        let adapter_id = runtime.state.borrow().head.as_ref().map(|head| head.adapter);
        let Some(adapter) = adapter_id.and_then(|adapter_id| self.adapter(adapter_id)) else { return };
        if !adapter.has_session(&runtime.id) {
            return;
        }
        if let Err(error) = adapter.stop_session(&runtime.id, StopSessionOptions::default()).await {
            self.logger.warn(&format!("agent-host: could not stop {}'s resumed session during a stop", runtime.id), Some((&error).into()));
        }
    }

    /// Drops the resume mark of a thread this host could not load, straight on `meta.json`. A failure is logged.
    pub(crate) async fn clear_goal_resume_mark_on_disk(self: &Rc<Self>, thread_id: &str) {
        let cleared = async {
            let persisted = self.store.load_head(thread_id, LoadHeadOptions { seed_runtime: Some(false) }).await?;
            let Some(mut head) = persisted.filter(|head| head.resume_goal_after_restart || head.goal_held_for_handover) else { return Ok(()) };
            head.resume_goal_after_restart = false;
            head.goal_held_for_handover = false;
            self.store.save_head(&head).await
        };
        if let Err(error) = cleared.await {
            self.logger.warn(&format!("agent-host: could not clear {thread_id}'s goal resume mark"), Some((&error).into()));
        }
    }

    /// The threads whose goal this host holds, in the order they were held.
    fn held_thread_ids(&self) -> Vec<String> {
        self.goals_held.borrow().iter().cloned().collect()
    }

    /// `POST /goals/hold`, the lease's renewal: hold goals only when they are the last thing in the drain's way, and let go of a held one that has sat idle
    /// behind other work for too long. IN THE WAY is every thread with background work (a hold never ends background work, a held or holdable thread's own
    /// included) and every thread with a turn running that is neither held nor holdable. The answer waits for this request's pauses, each on its thread's effect
    /// queue and bounded there, never for a release: a thread being let go of counts as held until its release has run.
    pub(crate) fn hold_continuing_goals(self: &Rc<Self>) -> Promise<Result<Vec<String>>> {
        let core = self.clone();
        rt::spawn(async move {
            // A stop is under way: the handover carries every mark there is, and a pause sent now would race the teardown.
            if core.host_stopping() {
                return Ok(core.held_thread_ids());
            }
            let now = clock_ms(&core);
            core.goal_hold_until.set(Some(now + GOAL_HOLD_LEASE_MS));
            if core.goal_hold_timer.borrow().is_none() {
                core.arm_goal_hold_timer(GOAL_HOLD_LEASE_MS);
            }
            let holdable: IndexMap<String, (Rc<ThreadRuntime>, Rc<dyn AgentAdapter>)> = core
                .all_runtimes()
                .into_iter()
                .filter_map(|runtime| core.holdable_goal_adapter(&runtime).map(|adapter| (runtime.id.clone(), (runtime, adapter))))
                .collect();
            let mut in_the_way: IndexSet<String> = core.background_work_thread_ids().into_iter().collect();
            for thread_id in core.active_turn_thread_ids() {
                if !core.goals_held.borrow().contains(&thread_id) && !holdable.contains_key(&thread_id) {
                    in_the_way.insert(thread_id);
                }
            }
            if let Some(first) = in_the_way.first() {
                core.logger.debug(
                    "agent-host: other work keeps the drain waiting; no new goal is held",
                    Some(json!({ "inTheWay": in_the_way.len(), "threadId": first }).into()),
                );
                core.let_go_of_idle_holds(now);
                return Ok(core.held_thread_ids());
            }
            core.goal_hold_idle_since.borrow_mut().clear();
            let holds: Vec<Promise<()>> = holdable.values().map(|(runtime, adapter)| core.hold_goal(runtime, adapter)).collect();
            for hold in holds {
                hold.await;
            }
            Ok(core.held_thread_ids())
        })
    }

    /// While other work is in the way: the idle clock of every held goal. One whose own turn runs has none; one whose turn is over starts one at this renewal,
    /// restarted by a turn that came and went since (the user's own message to it); one idle-held for [`GOAL_HOLD_IDLE_MS`] is let go of. Nothing bars the
    /// thread from being held again.
    pub(crate) fn let_go_of_idle_holds(self: &Rc<Self>, now_ms: i64) {
        for thread_id in self.held_thread_ids() {
            let Some(runtime) = self.runtime(&thread_id) else { continue };
            if self.current_session(&runtime).active_turn_id.is_some() {
                self.goal_hold_idle_since.borrow_mut().shift_remove(&thread_id);
                continue;
            }
            let started = self.goal_hold_idle_since.borrow().get(&thread_id).copied();
            let Some(started) = started else {
                self.goal_hold_idle_since.borrow_mut().insert(thread_id, now_ms);
                continue;
            };
            let since = started.max(self.last_turn_settled_at(&runtime).unwrap_or(started));
            if now_ms - since < GOAL_HOLD_IDLE_MS {
                self.goal_hold_idle_since.borrow_mut().insert(thread_id, since);
                continue;
            }
            self.goal_hold_idle_since.borrow_mut().shift_remove(&thread_id);
            self.logger.info(
                "agent-host: letting go of a goal held idle behind other work",
                Some(json!({ "threadId": thread_id, "idleMs": now_ms - since }).into()),
            );
            self.release_held_goal_later(&runtime, GoalReleaseReason::Idle);
        }
    }

    /// [`Self::release_held_goal`], on the thread's effect queue.
    fn release_held_goal_later(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, why: GoalReleaseReason) {
        let (core, thread) = (self.clone(), runtime.clone());
        let release = effect(move || async move {
            core.release_held_goal(&thread, why).await;
            Ok(())
        });
        self.run_effect(runtime, release).detach();
    }

    /// The adapter to pause a thread's goal through, when it can be held: the goal continues (the grace ignored, as at the handover: a late continuation must not
    /// slip through) on a live session, the provider takes goal commands, the thread is not held already, and the user did not act on its goal during this
    /// lease.
    pub(crate) fn holdable_goal_adapter(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<Rc<dyn AgentAdapter>> {
        if runtime.deleted.get() || self.goals_held.borrow().contains(&runtime.id) || self.goal_hold_released.borrow().contains(&runtime.id) {
            return None;
        }
        let head = self.head_of(runtime)?;
        let adapter = self.adapter(head.adapter).filter(|adapter| adapter.methods().goal_command)?;
        (self.goal_continues(runtime, Some(&adapter)) && self.session_is_live(runtime, &head, Some(&adapter))).then_some(adapter)
    }

    /// Hold one thread's goal, on its effect queue: behind whatever the thread already owes the provider, and never beside the user's own goal command, Stop or
    /// session stop, which run there too. Decided again there. The MARK comes first, in memory and on `meta.json`, and only then the pause: a crash between a
    /// pause that landed and a mark written after it would leave a paused goal nobody resumes, while a mark on a goal the pause never reached is harmless. A
    /// pause that did not land takes its mark back.
    pub(crate) fn hold_goal(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: &Rc<dyn AgentAdapter>) -> Promise<()> {
        let (core, thread, adapter) = (self.clone(), runtime.clone(), adapter.clone());
        let hold = effect(move || async move {
            let thread_id = &thread.id;
            // A retiring host holds without a lease (host updates P2.3 R19): the adopting host resumes it.
            let asked = core.goal_hold_until.get().is_some() || core.ownership.retiring();
            if !asked || core.host_stopping() || core.holdable_goal_adapter(&thread).is_none() {
                return Ok(());
            }
            thread.goal_held_for_handover.set(true);
            core.save_head_now(&thread).await;
            let pausing = adapter.goal_command(thread_id, HostGoalCommand::Pause, GoalCommandOptions::default());
            let deadline = DeadlineOptions::new(format!("goal-hold:{}", adapter.id()), AGENT_HOST_DEADLINES.goal_pause_ms);
            let answer = match with_deadline(pausing.clone(), deadline).await {
                Ok(answer) => answer,
                Err(error) => {
                    let detail = json!({ "threadId": thread_id, "error": describe_failure(&error) });
                    // A stop cut the pause short (its teardown rejects the request), but the request may have reached the provider, and a goal it paused with no
                    // mark would never be resumed. So the mark stays for the next host, whose resume asks the provider whether the goal is paused at all, and the
                    // thread counts as held: a stop that is aborted leaves it to this host's lease. No row: nobody knows whether it paused.
                    if core.host_stopping() {
                        core.goals_held.borrow_mut().insert(thread_id.clone());
                        core.logger.warn(
                            &format!("agent-host: a stop cut {thread_id}'s goal hold short; its mark stays for the next host"),
                            Some(detail.into()),
                        );
                        return Ok(());
                    }
                    core.unmark_unheld_goal(&thread).await;
                    core.logger.warn(
                        &format!("agent-host: could not hold {thread_id}'s goal for a deploy; the next renewal retries"),
                        Some(detail.into()),
                    );
                    // An expiry is no refusal: the pause may land yet, and a goal it pauses with no mark would never be resumed.
                    if error.is::<DeadlineExceededError>() {
                        core.adopt_late_pause(&thread, pausing);
                    }
                    return Ok(());
                }
            };
            if !answer.summary.is_empty() {
                core.unmark_unheld_goal(&thread).await;
                core.logger.info(
                    "agent-host: the provider paused no goal to hold",
                    Some(json!({ "threadId": thread_id, "answer": answer.summary }).into()),
                );
                return Ok(());
            }
            core.complete_hold(&thread).await;
            Ok(())
        });
        self.run_effect(runtime, hold)
    }

    /// The pause landed: held from here on, whatever changed while the provider answered. One row says why the goal stopped.
    pub(crate) async fn complete_hold(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        self.goals_held.borrow_mut().insert(runtime.id.clone());
        self.goal_hold_idle_since.borrow_mut().shift_remove(&runtime.id);
        self.append_goal_hold_row(runtime, GOAL_HELD_FOR_UPDATE_SUMMARY).await;
        // The lease ran out while the provider answered: nobody asks any more, so the release it would have had is owed now.
        if self.goal_hold_until.get().is_none() {
            self.check_goal_hold_lease();
        }
    }

    /// A pause that did not land: the mark set before it asked goes again.
    pub(crate) async fn unmark_unheld_goal(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        runtime.goal_held_for_handover.set(false);
        if !runtime.deleted.get() {
            self.save_head_now(runtime).await;
        }
    }

    /// A pause the hold stopped waiting for (its deadline expired) that lands after all is adopted as a hold, on the thread's effect queue, unless the
    /// thread is held already, the user acted on its goal during the lease, or it is gone.
    pub(crate) fn adopt_late_pause(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, pausing: Promise<Result<GoalCommandResult>>) {
        // Host updates (P2.3 R19): a retiring host keeps the thread while the pause may land yet.
        self.late_pauses.borrow_mut().insert(runtime.id.clone());
        let (core, runtime) = (self.clone(), runtime.clone());
        rt::spawn(async move {
            let late = pausing.await;
            core.late_pauses.borrow_mut().shift_remove(&runtime.id);
            if !late.is_ok_and(|late| late.summary.is_empty()) {
                return;
            }
            let (host, thread) = (core.clone(), runtime.clone());
            let adopt = effect(move || async move {
                let held = host.goals_held.borrow().contains(&thread.id);
                if held || host.goal_hold_released.borrow().contains(&thread.id) || thread.deleted.get() {
                    return Ok(());
                }
                host.logger.info(
                    "agent-host: a goal hold's late pause landed; the goal is held",
                    Some(json!({ "threadId": thread.id }).into()),
                );
                thread.goal_held_for_handover.set(true);
                host.save_head_now(&thread).await;
                host.complete_hold(&thread).await;
                Ok(())
            });
            core.run_effect(&runtime, adopt).detach();
        })
        .detach();
    }

    /// (Re)arm the lease's clock.
    pub(crate) fn arm_goal_hold_timer(self: &Rc<Self>, ms: i64) {
        let core = self.weak();
        let timer = time::set_timeout(ms.max(0), move || {
            let Some(core) = core.upgrade() else { return };
            core.goal_hold_timer.replace(None);
            core.check_goal_hold_lease();
        })
        .unref();
        let previous = self.goal_hold_timer.replace(Some(timer));
        if let Some(previous) = previous {
            previous.clear();
        }
    }

    /// The lease's clock: a lease renewed since the timer was set is waited out for its remainder; one that ran out ends (this lease's releases and idle clocks
    /// are forgotten) and every held goal is released. Nothing at all while a stop is under way: the handover carries every mark, and a resume sent now would
    /// start a turn the teardown kills; a stop that is aborted checks again (`clear_continuation_markers`).
    pub(crate) fn check_goal_hold_lease(self: &Rc<Self>) {
        // Retiring (host updates P2.3 R19): a held goal goes to the adopting host with its mark.
        if self.host_stopping() || self.ownership.retiring() {
            return;
        }
        if let Some(until) = self.goal_hold_until.get() {
            let remaining = until - clock_ms(self);
            if remaining > 0 {
                self.arm_goal_hold_timer(remaining);
                return;
            }
            self.goal_hold_until.set(None);
            self.goal_hold_released.borrow_mut().clear();
            self.goal_hold_idle_since.borrow_mut().clear();
        }
        for thread_id in self.held_thread_ids() {
            match self.runtime(&thread_id) {
                Some(runtime) => self.release_held_goal_later(&runtime, GoalReleaseReason::Lease),
                None => {
                    self.goals_held.borrow_mut().shift_remove(&thread_id);
                }
            }
        }
    }

    /// This host lets go of one held goal (the lease ran out with the host still up, or the goal sat idle behind other work for [`GOAL_HOLD_IDLE_MS`]) and resumes
    /// it, then clears its mark. A resume that does not happen is said on the timeline and the mark goes anyway: the goal stays paused for the user. Skipped when
    /// the user took the goal back first, when a new lease began before a LEASE release ran, and while a stop is under way, one that begins while the provider
    /// answers included: the next host owes it back.
    pub(crate) async fn release_held_goal(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, why: GoalReleaseReason) {
        if !self.goals_held.borrow().contains(&runtime.id) || self.host_stopping() {
            return;
        }
        if why == GoalReleaseReason::Lease && self.goal_hold_until.get().is_some() {
            return;
        }
        self.goals_held.borrow_mut().shift_remove(&runtime.id);
        self.goal_hold_idle_since.borrow_mut().shift_remove(&runtime.id);
        self.resume_held_session(runtime).await;
        if self.host_stopping() {
            self.goals_held.borrow_mut().insert(runtime.id.clone());
            return;
        }
        runtime.goal_held_for_handover.set(false);
        if !runtime.deleted.get() {
            self.save_head_now(runtime).await;
        }
    }

    /// The held thread's session, started again from its cursor when it is gone, then its goal ([`Self::resume_held_goal`]). Nothing is started for a goal that
    /// ended meanwhile. A session this starts while a stop is under way is stopped again (it would outlive `stop_all`). A session that cannot be brought back is
    /// the resume's failure, said on the timeline.
    pub(crate) async fn resume_held_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        let head = self.head_of(runtime);
        let adapter = head.as_ref().and_then(|head| self.adapter(head.adapter));
        if head.is_some() && self.held_goal_may_go_on(runtime) {
            let was_live = adapter.as_ref().is_some_and(|adapter| adapter.has_session(&runtime.id));
            if let Err(error) = self.ensure_session(runtime, EnsureSessionOptions::default()).await {
                if self.host_stopping() {
                    return;
                }
                self.logger.warn(
                    &format!("agent-host: could not bring back {}'s session to resume its held goal", runtime.id),
                    Some((&error).into()),
                );
                self.append_goal_resume_failed(runtime).await;
                return;
            }
            if self.host_stopping() {
                if !was_live {
                    self.stop_resumed_session(runtime).await;
                }
                return;
            }
        }
        self.resume_held_goal(runtime, adapter.as_ref()).await;
    }

    pub(crate) fn resume_goal_sessions_after_handover(self: &Rc<Self>, thread_ids: &[String]) -> Promise<Result<Vec<String>>> {
        let core = self.clone();
        let thread_ids: IndexSet<String> = thread_ids.iter().cloned().collect();
        rt::spawn(async move {
            let mut taken = Vec::new();
            for thread_id in thread_ids {
                if core.host_stopping() {
                    break;
                }
                // Off `meta.json` first, as the reconcile decides: an unknown or unsafe id is never folded, let alone given a runtime.
                let persisted = core.store.load_head(&thread_id, LoadHeadOptions { seed_runtime: Some(false) }).await.unwrap_or(None);
                if persisted.is_none() {
                    continue;
                }
                let runtime = match core.load_runtime(&thread_id).await {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        core.logger.warn(&format!("agent-host: could not load {thread_id} to resume its goal session"), Some((&error).into()));
                        continue;
                    }
                };
                if runtime.deleted.get() {
                    continue;
                }
                // On the effect queue, so the mark lands between the thread's own effects; `resume_goal_session` clears it (on success, on failure, for a closed
                // tab) exactly as it clears a handover's.
                let (host, thread) = (core.clone(), runtime.clone());
                let mark = effect(move || async move {
                    if !thread.deleted.get() {
                        thread.resume_goal_after_restart.set(true);
                        host.save_head_now(&thread).await;
                    }
                    Ok(())
                });
                core.run_effect(&runtime, mark).await;
                if runtime.deleted.get() {
                    continue;
                }
                core.goal_resume_pending.borrow_mut().insert(thread_id.clone());
                taken.push(thread_id);
            }
            if !taken.is_empty() {
                core.logger.info(
                    "agent-host: resuming Codex goal sessions a legacy handover stopped",
                    Some(json!({ "threads": taken.len() }).into()),
                );
            }
            // After the gate, a macrotask later, and a no-op before it, the gate starting them then.
            core.start_goal_resumes();
            Ok(taken)
        })
    }

    /// Goals §5.7, the user wins: the user's own action on a thread's goal (a host `/goal` command, a Stop, a session stop, deleting the thread) takes a hold back,
    /// and NOTHING is resumed. While a lease runs, the thread is not held again before it runs out, held at the time or not: a hold queued behind the action
    /// decided on a fold that has not heard of it yet. A pending mark a previous host handed over goes the same way. Called from that action's own effect, on the
    /// thread's effect queue. Answers whether a mark was cleared; the caller writes the head, once.
    pub(crate) fn release_goal_hold_for_user(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> bool {
        if self.goal_hold_until.get().is_some() {
            self.goal_hold_released.borrow_mut().insert(runtime.id.clone());
        }
        runtime.goal_resumed_at.set(None);
        self.goal_hold_idle_since.borrow_mut().shift_remove(&runtime.id);
        let held = self.goals_held.borrow_mut().shift_remove(&runtime.id) || runtime.goal_held_for_handover.get();
        if !held {
            return false;
        }
        runtime.goal_held_for_handover.set(false);
        self.logger.info(
            "agent-host: the user took back a goal held for a deploy; nothing is resumed",
            Some(json!({ "threadId": runtime.id }).into()),
        );
        true
    }
}
