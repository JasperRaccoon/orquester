//! The continuation markers of an intentional stop, crash-resume counting, pending wakes, background work (orchestrator.ts 7343–7851, 8786–8882,
//! 10651–10678).
use super::state::*;
use super::*;
use super::commit::{ActivityInput, PersistSessionOptions};
use super::reconcile::is_live_orphan;
use indexmap::IndexSet;
use orq_agent_host_1::agent_host::services::LoadHeadOptions;
use orq_agent_host_boxes_1::agent_host::adapter::{SendTurnInput, SendTurnResult};
use orq_agent_host_orchestration_1::agent_host::orchestration::pending_wake::{
    MAX_WAKE_DELIVERY_ATTEMPTS, PENDING_WAKE_EXPIRY_MS, WAKE_NOTE_SUMMARY, WakeNoteOutcome, stopped_background_work, wake_expired, wake_note_detail,
    wake_prompt, waking_task_end, with_wake_task,
};
use orq_agent_host_orchestration_2::agent_host::orchestration::events::describe_failure;
use orq_agent_host_orchestration_3::agent_host::orchestration::continuation_policy::{StopMarkInput, named_live_work, request_pending, stop_mark_for};
use orq_agent_host_store_1::agent_host::orchestration::leftover_work::{StoppedWorkTask, stopped_work_notice};
use orq_agent_host_store_1::agent_host::store::binding::binding_resume_cursor;
use orq_agent_host_support_1::agent_host::host_protocol::{CONTINUATION_FAILED_MESSAGE, CONTINUATION_SEND_FAILED_MESSAGE};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, ContinuationStoppedWork, ContinueAfterRestart, InteractionMode, PendingWake, ProviderSessionBindingPatch, ProviderSessionStatus,
    RuntimeEventBody, RuntimeSubagentAgentKind, RuntimeSubagentStatus, ThreadActivityItem, ThreadActivityTone, ThreadSessionState, ThreadSessionStatus,
    is_historical_runtime_event, task_stop_refusal,
};
use rt::{date, str16, time};
use serde_json::{Map, json};

/// `(await question?.(subject)) === true`.
pub(super) async fn asks(question: Option<&AsyncPredicate>, subject: &str) -> Result<bool> {
    match question {
        Some(question) => question(subject).await,
        None => Ok(false),
    }
}

/// `{ status }`.
pub(super) fn binding_status(status: ProviderSessionStatus) -> ProviderSessionBindingPatch {
    ProviderSessionBindingPatch { status: Some(status), ..Default::default() }
}

impl Core {
    /// Set (or drop) the marker and rewrite the head.
    pub(crate) async fn write_marker(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, marker: Option<ContinueAfterRestart>) {
        runtime.continue_after_restart.replace(marker);
        self.save_head_now(runtime).await;
    }

    /// The thread moved on from the turn a `/stop` marked: the user ended its session, or a new turn started. Best-effort: a failure is logged.
    pub(crate) async fn drop_continuation_marker(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        if runtime.continue_after_restart.borrow().is_none() {
            return;
        }
        self.write_marker(runtime, None).await;
    }

    /// The crash-resumed turn is behind the thread: the next unexpected stop counts from one. Best-effort.
    pub(crate) async fn drop_crash_resume(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        if runtime.crash_resumed_turn.borrow().is_none() {
            return;
        }
        runtime.crash_resumed_turn.replace(None);
        self.save_head_now(runtime).await;
    }

    pub(crate) fn clear_pending_wake(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Promise<()> {
        let (core, runtime) = (self.clone(), runtime.clone());
        rt::spawn(async move {
            let timer = core.pending_wake_timers.borrow_mut().shift_remove(&runtime.id);
            if let Some(timer) = timer {
                timer.clear();
            }
            if runtime.pending_wake.take().is_none() {
                return;
            }
            core.save_head_now(&runtime).await;
        })
    }

    /// Clears the wake once `PENDING_WAKE_EXPIRY_MS` passed with no turn: the provider will not start one.
    pub(crate) fn arm_pending_wake_expiry(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        let Some(since) = runtime.pending_wake.borrow().as_ref().map(|wake| wake.since.clone()) else { return };
        if self.pending_wake_timers.borrow().contains_key(&runtime.id) {
            return;
        }
        let remaining = date::parse_ms(&since).map_or(0, |since| (since + PENDING_WAKE_EXPIRY_MS - self.now_ms()).max(0));
        let (core, thread) = (self.weak(), runtime.clone());
        let timer = time::set_timeout(remaining, move || {
            let Some(core) = core.upgrade() else { return };
            core.pending_wake_timers.borrow_mut().shift_remove(&thread.id);
            if core.host_stopping() {
                return;
            }
            let now = core.now_ms();
            let Some(expired) = thread.pending_wake.borrow().as_ref().map(|wake| wake_expired(wake, now)) else { return };
            if !expired {
                core.arm_pending_wake_expiry(&thread);
                return;
            }
            core.logger.info(
                &format!("agent-host: {}'s provider never picked up its finished background work; no longer holding it", thread.id),
                None,
            );
            core.clear_pending_wake(&thread).detach();
        })
        .unref();
        self.pending_wake_timers.borrow_mut().insert(runtime.id.clone(), timer);
    }

    /// The pending-wake transition of one runtime event: a turn starting consumes the wake; a background task's own end while no turn runs, on a provider
    /// that wakes the agent for it, is one. The in-memory mark is set before this returns; the head write it needs is the returned promise (`None` when
    /// nothing changed), so `meta.json` holds it before the event is ingested.
    pub(crate) fn note_pending_wake(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        adapter: &Rc<dyn AgentAdapter>,
        event: &RuntimeEvent,
    ) -> Option<Promise<()>> {
        if is_historical_runtime_event(event) {
            return None;
        }
        if matches!(event.body, RuntimeEventBody::TurnStarted(_)) {
            let waiting = runtime.pending_wake.borrow().is_some() || self.pending_wake_timers.borrow().contains_key(&runtime.id);
            return waiting.then(|| self.clear_pending_wake(runtime));
        }
        if adapter.capabilities().wakes_on_background_completion != Some(true) {
            return None;
        }
        // A turn running takes the result in itself: a completion during a turn is followed by no wake of its own.
        if self.current_session(runtime).active_turn_id.is_some() {
            return None;
        }
        let task = waking_task_end(event, &self.clock.now_iso())?;
        let wake = with_wake_task(runtime.pending_wake.borrow().as_ref(), task);
        runtime.pending_wake.replace(Some(wake));
        self.arm_pending_wake_expiry(runtime);
        let (core, runtime) = (self.clone(), runtime.clone());
        Some(rt::spawn(async move { core.save_head_now(&runtime).await }))
    }

    /// Host updates: `meta.json` says whether background work runs in the thread, rewritten only when that changes. `None` when
    /// nothing changed.
    pub(crate) fn sync_background_work_mark(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<Promise<()>> {
        if runtime.deleted.get() || runtime.state.borrow().head.is_none() {
            return None;
        }
        let live = !self.liveness.live_tasks(&runtime.id).is_empty();
        if live == runtime.background_work_live.get() {
            return None;
        }
        runtime.background_work_live.set(live);
        // The work a crash-resumed turn left running ended, with no turn running: the next unexpected stop counts from one again.
        if !live && self.current_session(runtime).active_turn_id.is_none() {
            runtime.crash_resumed_turn.replace(None);
        }
        let (core, runtime) = (self.clone(), runtime.clone());
        Some(rt::spawn(async move { core.save_head_now(&runtime).await }))
    }

    /// What of its adapter's work outlives a stop of the thread's session (Grok's shells): never counted as stopped by a restart or a crash.
    pub(crate) fn stop_survival_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<Rc<AdapterCapabilities>> {
        let adapter_id = runtime.state.borrow().head.as_ref()?.adapter;
        Some(self.adapter(adapter_id)?.capabilities())
    }

    /// What `/stop` is about to kill in the thread, named for the continue prompt.
    pub(crate) fn live_work_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Vec<ContinuationStoppedWork> {
        let live = self.liveness.live_tasks(&runtime.id);
        let survival = self.stop_survival_of(runtime);
        let state = runtime.state.borrow();
        named_live_work(&live, &state.roster, |task_id| launch_command_of(&state.activities, task_id), survival.as_deref())
    }

    pub(crate) fn background_tasks(self: &Rc<Self>) -> Vec<AgentHostBackgroundTask> {
        let mut tasks = Vec::new();
        for runtime in self.all_runtimes() {
            let live = self.liveness.live_tasks(&runtime.id);
            if live.is_empty() {
                continue;
            }
            let can_stop = self.stop_survival_of(&runtime).is_some_and(|capabilities| capabilities.supports_task_stop == Some(true));
            let state = runtime.state.borrow();
            for task in live {
                let row = state.roster.iter().find(|agent| agent.id == task.task_id);
                let command = launch_command_of(&state.activities, &task.task_id);
                let title = row.map(|row| row.title.clone()).filter(|title| !str16::trim(title).is_empty()).or(task.title);
                tasks.push(AgentHostBackgroundTask {
                    thread_id: runtime.id.clone(),
                    kind: task.kind,
                    since: task.since,
                    task_type: task.task_type,
                    title,
                    command,
                    stoppable: can_stop && task_stop_refusal(&state.roster, &task.task_id).is_none(),
                    task_id: task.task_id,
                });
            }
        }
        tasks
    }

    /// Every live mark, an expired one excepted.
    pub(crate) fn pending_wakes(self: &Rc<Self>) -> Vec<AgentHostPendingWake> {
        let now = self.now_ms();
        let mut wakes = Vec::new();
        for runtime in self.all_runtimes() {
            let wake = runtime.pending_wake.borrow();
            if let Some(wake) = wake.as_ref().filter(|wake| !runtime.deleted.get() && !wake_expired(wake, now)) {
                wakes.push(AgentHostPendingWake { thread_id: runtime.id.clone(), since: wake.since.clone() });
            }
        }
        wakes
    }

    /// The previous host left a pending wake nobody consumed. Under the continuation rules the agent is handed the results in a turn of their own, with
    /// a visible row saying so; otherwise the row says what finished and that a message continues. Either way the mark goes, so nothing is delivered twice.
    pub(crate) async fn deliver_pending_wake(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: Rc<ThreadHead>, wake: PendingWake) -> Result<()> {
        let thread_id = &runtime.id;
        // A queued message the dead host never sent is settled first, as on any first load; then a session that still reads running (the provider's wake
        // was streaming when its process died, no turn open yet) is stopped at the time it last wrote. Nothing the user asked for failed, so neither is
        // an error.
        self.settle_stale_pending_turns(runtime).await?;
        if is_live_orphan(&head) && self.current_session(runtime).status != ThreadSessionStatus::Stopped {
            let session = ThreadSessionState { status: ThreadSessionStatus::Stopped, active_turn_id: None, ..self.current_session(runtime) };
            let options = PersistSessionOptions { occurred_at: Some(self.crash_settle_at(runtime)), force: true, ..Default::default() };
            self.persist_session(runtime, session, options).await?;
        }
        // No marker can name anything here: any turn after the wake consumed it.
        if runtime.continue_after_restart.borrow().is_some() {
            self.write_marker(runtime, None).await;
        }
        // What the dead process still ran is closed and named before anything is continued, and is listed to the agent below.
        self.repair_leftovers(runtime, None).await;
        let closed = runtime.deleted.get() || asks(self.options.is_thread_closed.as_ref(), thread_id).await?;
        if closed {
            self.clear_pending_wake(runtime).await;
            return Ok(());
        }
        // Not a shell its adapter leaves running (Grok's): a crash's closings read it stopped, but its process runs on.
        let shells_survive = self.stop_survival_of(runtime).is_some_and(|capabilities| capabilities.background_shells_outlive_session == Some(true));
        let mut stopped_work = stopped_background_work(&runtime.state.borrow().roster, &wake);
        stopped_work.retain(|row| !(shells_survive && row.agent_kind == RuntimeSubagentAgentKind::Background));
        let attempt = if wake.prepared == Some(true) { wake.attempt.unwrap_or(1) } else { 0 } + 1;
        let opt_in = asks(self.options.continuation_enabled.as_ref(), &head.project_path).await?;
        let has_cursor = self.persisted_resume_cursor(runtime, &head).is_some();
        let outcome = if !opt_in {
            WakeNoteOutcome::OptedOut
        } else if !has_cursor {
            WakeNoteOutcome::NoCursor
        } else if attempt > MAX_WAKE_DELIVERY_ATTEMPTS {
            WakeNoteOutcome::Attempts
        } else {
            WakeNoteOutcome::Delivered
        };
        // Not run before it is awaited.
        let note = async {
            let task_ids: Vec<&str> = wake.tasks.iter().map(|task| task.task_id.as_str()).collect();
            let mut payload = Map::new();
            payload.insert("pendingWake".to_owned(), json!({ "taskIds": task_ids, "outcome": outcome }));
            let row = ActivityInput {
                kind: "runtime.warning".to_owned(),
                tone: Some(ThreadActivityTone::Info),
                summary: WAKE_NOTE_SUMMARY.to_owned(),
                detail: Some(wake_note_detail(&wake, &stopped_work, outcome)),
                payload: Some(payload),
                ..Default::default()
            };
            if let Err(error) = self.append_activity(runtime, row).await {
                self.logger.warn(&format!("agent-host: could not note the finished background work of {thread_id}"), Some((&error).into()));
            }
        };
        if outcome != WakeNoteOutcome::Delivered {
            note.await;
            self.clear_pending_wake(runtime).await;
            // A delivery the previous host prepared left the session `starting`.
            if self.current_session(runtime).status == ThreadSessionStatus::Starting {
                self.upsert_binding(runtime, binding_status(ProviderSessionStatus::Stopped)).await;
                let session = ThreadSessionState { status: ThreadSessionStatus::Stopped, active_turn_id: None, ..self.current_session(runtime) };
                self.persist_session(runtime, session, PersistSessionOptions::default()).await?;
            }
            return Ok(());
        }
        // Durable first, dispatched second, as a continuation's prepare.
        let prepared = async {
            runtime.pending_wake.replace(Some(PendingWake { prepared: Some(true), attempt: Some(attempt), ..wake.clone() }));
            self.save_head_now(runtime).await;
            self.upsert_binding(runtime, binding_status(ProviderSessionStatus::Starting)).await;
            let session = ThreadSessionState { status: ThreadSessionStatus::Starting, active_turn_id: None, ..self.current_session(runtime) };
            self.persist_session(runtime, session, PersistSessionOptions::default()).await
        };
        if let Err(error) = prepared.await {
            self.logger.warn(&format!("agent-host: failed to prepare handing {thread_id} its finished background work"), Some((&error).into()));
            self.clear_pending_wake(runtime).await;
            return self.settle_as_error(runtime, CONTINUATION_FAILED_MESSAGE, None).await;
        }
        self.logger.info(
            &format!(
                "agent-host: handing {thread_id} the background work that finished while the host restarted (attempt {attempt} of {MAX_WAKE_DELIVERY_ATTEMPTS})"
            ),
            None,
        );
        note.await;
        let input = wake_prompt(&wake, &stopped_work);
        let (core, thread, adapter_id) = (self.clone(), runtime.clone(), head.adapter);
        let deliver = effect(move || async move {
            if let Err(error) = core.send_wake_turn(&thread, adapter_id, input).await {
                // The stop itself most likely tore the start down: the prepared wake is the next host's.
                let prepared = thread.pending_wake.borrow().as_ref().is_some_and(|wake| wake.prepared == Some(true));
                if core.host_stopping() && prepared {
                    core.logger.info(
                        &format!("agent-host: stopping while handing {} its finished background work; the next host hands it over", thread.id),
                        None,
                    );
                    return Ok(());
                }
                core.logger.warn(&format!("agent-host: failed to hand {} its finished background work", thread.id), Some((&error).into()));
                core.clear_pending_wake(&thread).await;
                core.settle_as_error(&thread, CONTINUATION_SEND_FAILED_MESSAGE, None).await?;
            }
            Ok(())
        });
        self.run_effect(runtime, deliver).detach();
        Ok(())
    }

    /// [`Self::deliver_pending_wake`]'s turn of its own.
    async fn send_wake_turn(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter_id: AgentAdapterId, input: String) -> Result<()> {
        self.ensure_session(runtime, EnsureSessionOptions { pending_turn_start: true, ..Default::default() }).await?;
        let adapter = self.adapter_for(adapter_id)?;
        let result = adapter
            .send_turn(SendTurnInput {
                thread_id: runtime.id.clone(),
                input,
                attachments: Vec::new(),
                model_selection: None,
                interaction_mode: InteractionMode::Default,
                continuation: None,
            })
            .await?;
        self.record_running_turn(runtime, result).await?;
        self.watchdog_for(runtime);
        self.clear_pending_wake(runtime).await;
        Ok(())
    }

    /// What the host records of a turn it sent for a restart: the binding, then the session.
    pub(super) async fn record_running_turn(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, result: SendTurnResult) -> Result<()> {
        let patch = ProviderSessionBindingPatch { resume_cursor: result.resume_cursor.clone(), ..binding_status(ProviderSessionStatus::Running) };
        self.upsert_binding(runtime, patch).await;
        let mut session = ThreadSessionState {
            status: ThreadSessionStatus::Running,
            active_turn_id: Some(result.turn_id),
            ..self.current_session(runtime)
        };
        let fresh_cursor = result.resume_cursor.is_some();
        if let Some(resume_cursor) = result.resume_cursor {
            session.set_resume_cursor(resume_cursor);
        }
        self.persist_session(runtime, session, PersistSessionOptions { fresh_cursor, ..Default::default() }).await
    }

    /// The background work this host's teardown stopped, named in the chat.
    pub(crate) async fn note_work_the_teardown_stopped(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        let Some(since) = self.teardown_started_at.borrow().as_deref().map(date::parse) else { return };
        if runtime.deleted.get() || runtime.state.borrow().head.is_none() {
            return;
        }
        let stopped: Vec<StoppedWorkTask> = {
            let state = runtime.state.borrow();
            let rows = state.roster.iter().filter(|row| {
                // A row its adapter closed as LEFT RUNNING (a Grok shell) did not stop.
                if row.status != RuntimeSubagentStatus::Interrupted || row.left_running == Some(true) || row.parent_agent_id.is_some() {
                    return false;
                }
                let ended = row.completed_at.as_deref().map_or(f64::NAN, date::parse);
                ended.is_finite() && ended >= since
            });
            rows.map(|row| StoppedWorkTask {
                name: if str16::trim(&row.title).is_empty() { row.id.clone() } else { row.title.clone() },
                background: row.agent_kind == RuntimeSubagentAgentKind::Background,
            })
            .collect()
        };
        let Some(notice) = stopped_work_notice(&stopped) else { return };
        let row = ActivityInput {
            kind: "runtime.warning".to_owned(),
            tone: Some(ThreadActivityTone::Info),
            summary: notice.summary,
            detail: Some(notice.detail),
            ..Default::default()
        };
        if let Err(error) = self.append_activity(runtime, row).await {
            self.logger.warn(&format!("agent-host: could not note the background work {}'s teardown stopped", runtime.id), Some((&error).into()));
        }
    }

    pub(crate) fn mark_threads_for_continuation(self: &Rc<Self>) -> Promise<Result<Vec<String>>> {
        let core = self.clone();
        rt::spawn(async move {
            // The intentional stop begins here: a goal resume that has not reached the provider yet must not start a child now.
            core.handover_started.set(true);
            let now = core.clock.now_iso();
            core.teardown_started_at.borrow_mut().get_or_insert(now);
            let mut marked = Vec::new();
            // `/stop` is the deploy handover's critical path. Most production threads are idle and some have 40-100 MB histories, so only a thread that can
            // be running is loaded: every thread this host serves, every thread with a live provider session, and an unloaded thread only when its
            // `meta.json` (read alone, never the log) says a turn is running, the project opted in, and a cursor exists (the last two repeated after the
            // load), or when it cannot be read at all. `binding.json` is small too and stays the cursor authority. A continuing goal has a live
            // session, so its thread is a candidate already. A goal a deploy HOLDS has its mark on `meta.json` since the pause landed, and every
            // head rewrite below carries it (`with_head_only_state`).
            let mut candidates: IndexSet<String> = core.runtimes.borrow().keys().cloned().collect();
            let live_sessions = core.live_session_thread_ids();
            for thread_id in core.store.list_threads().await? {
                // Host updates: another host's thread is never marked here.
                if core.ownership.is_foreign(&thread_id) || candidates.contains(&thread_id) {
                    continue;
                }
                // Undecidable from the small files (an error): the fold below decides, and logs.
                if live_sessions.contains(&thread_id) || core.may_run_on_disk(&thread_id).await.unwrap_or(true) {
                    candidates.insert(thread_id);
                }
            }
            for thread_id in candidates {
                match core.mark_for_continuation(&thread_id).await {
                    Ok(true) => marked.push(thread_id),
                    Ok(false) => {}
                    Err(error) => core.logger.warn(&format!("agent-host: failed to mark {thread_id} for continuation"), Some((&error).into())),
                }
            }
            Ok(marked)
        })
    }

    /// Whether an unloaded thread's small files say a turn a restart may continue is running. No head at all says nothing: true.
    async fn may_run_on_disk(self: &Rc<Self>, thread_id: &str) -> Result<bool> {
        let Some(head) = self.store.load_head(thread_id, LoadHeadOptions { seed_runtime: Some(false) }).await? else { return Ok(true) };
        let session = &head.session;
        if session.status != ThreadSessionStatus::Running || session.active_turn_id.is_none() {
            return Ok(false);
        }
        if !asks(self.options.continuation_enabled.as_ref(), &head.project_path).await? {
            return Ok(false);
        }
        let binding = self.store.load_binding(thread_id).await.unwrap_or(None);
        Ok(binding_resume_cursor(binding.as_ref()).is_some() || session.resume_cursor.is_some())
    }

    /// One candidate of [`Self::mark_threads_for_continuation`]. The authoritative fold: every predicate is repeated on it, in case the turn settled
    /// since. True when it was marked.
    async fn mark_for_continuation(self: &Rc<Self>, thread_id: &str) -> Result<bool> {
        let runtime = self.load_runtime(thread_id).await?;
        let Some(head) = self.head_of(&runtime) else { return Ok(false) };
        if runtime.deleted.get() {
            return Ok(false);
        }
        // A pending wake is its own handover: written when the task ended, written again here so the next host finds it whatever came between.
        if runtime.pending_wake.borrow().is_some() {
            self.save_head_now(&runtime).await;
        }
        // Only threads with a usable cursor. The cursor is read from the BINDING: a marker is only ever written for a thread that really can be
        // resumed, and the head's copy is a projection that an event may already have replaced.
        if self.persisted_resume_cursor(&runtime, &head).is_none() {
            return Ok(false);
        }
        // A thread is continued only where the project opted in (a per-project choice over a host-wide default): a marker written for an opted-out thread
        // would make the next boot resume it, as the reconcile trusts a marker on its own.
        // A goal the provider continues by itself is resumed WITHOUT that opt-in: setting the goal was the user's opt-in to autonomous work.
        // Only one that IS continuing, on a live session: a goal whose session the user stopped must not be revived by a deploy. Both marks when both apply
        // (a manual stop mid-turn in an opted-in project): the turn is continued and the goal's session resumed.
        let adapter = self.adapter(head.adapter);
        let resume_goal = self.goal_continues(&runtime, adapter.as_ref()) && self.session_is_live(&runtime, &head, adapter.as_ref());
        // Host updates (`continuation_policy`): the running turn, or, with none, a revival of the subagents and background commands this stop kills;
        // never a turn the user's Stop is ending. A goal's own resume (or hold) brings its session back already: no revival turn.
        let mark = if asks(self.options.continuation_enabled.as_ref(), &head.project_path).await? {
            let live = self.live_work_of(&runtime);
            let state = runtime.state.borrow();
            stop_mark_for(StopMarkInput {
                status: head.session.status,
                active_turn_id: head.session.active_turn_id.as_deref(),
                turns: &state.turns,
                live: &live,
                request_pending: request_pending(&state.pending),
                user_interrupted_turn_id: runtime.user_interrupted_turn_id.borrow().as_deref(),
                now_ms: self.now_ms(),
            })
        } else {
            None
        };
        let turn_to_continue = mark.filter(|mark| !mark.revival || (!resume_goal && !runtime.goal_held_for_handover.get()));
        if turn_to_continue.is_none() && !resume_goal {
            return Ok(false);
        }
        if resume_goal {
            runtime.resume_goal_after_restart.set(true);
        }
        // Stamped (`marked_at`): only a marker this code wrote may continue a turn the host's own teardown then settles (`continues_settled_turn`).
        let marker = match turn_to_continue {
            Some(mark) => Some(ContinueAfterRestart { marked_at: Some(self.clock.now_iso()), ..mark.into() }),
            None => runtime.continue_after_restart.borrow().clone(),
        };
        self.write_marker(&runtime, marker).await;
        Ok(true)
    }

    pub(crate) fn clear_continuation_markers(self: &Rc<Self>, thread_ids: &[String]) -> Promise<Result<()>> {
        let (core, thread_ids) = (self.clone(), thread_ids.to_vec());
        rt::spawn(async move {
            // The stop was aborted. No resume is restarted from here: this path runs when a teardown failed part-way, and a goal a resume skipped keeps its
            // mark on disk for the next boot.
            core.handover_started.set(false);
            core.teardown_started_at.replace(None);
            for thread_id in thread_ids {
                let Some(runtime) = core.runtime(&thread_id) else { continue };
                // Both kinds: a cancelled restart must not resume anything next boot.
                runtime.resume_goal_after_restart.set(false);
                core.write_marker(&runtime, None).await;
            }
            // A deploy's hold is not one of this stop's markers; it has its own lease, which the stop only suspended. This host lives on, so the
            // lease counts again: re-armed, or released at once if it ran out while the stop was under way.
            core.check_goal_hold_lease();
            Ok(())
        })
    }

    /// A continuation whose start failed for a transient reason is tried again after `delay_ms`, with a row that says so. Its prepared marker and the
    /// session's `starting` stay as they are meanwhile. The retry is dropped when the thread moved on or this host began to stop.
    pub(crate) async fn retry_continuation_later(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, error: &Error, delay_ms: i64, retry: EffectTask) {
        // `Math.round`.
        let seconds = (delay_ms as f64 / 1000.0 + 0.5).floor() as i64;
        let row = ActivityInput {
            kind: "runtime.warning".to_owned(),
            tone: Some(ThreadActivityTone::Info),
            summary: "Could not continue after the restart yet".to_owned(),
            detail: Some(format!("The agent did not start ({}). Trying again in {seconds} seconds.", describe_failure(error))),
            ..Default::default()
        };
        if let Err(append_error) = self.append_activity(runtime, row).await {
            self.logger.warn(&format!("agent-host: could not note the continuation retry of {}", runtime.id), Some((&append_error).into()));
        }
        if let Some(timer) = self.continuation_retry_timers.borrow().get(&runtime.id) {
            timer.clear();
        }
        let (core, thread) = (self.weak(), runtime.clone());
        let timer = time::set_timeout(delay_ms, move || {
            let Some(core) = core.upgrade() else { return };
            core.continuation_retry_timers.borrow_mut().shift_remove(&thread.id);
            let prepared = thread.continue_after_restart.borrow().as_ref().is_some_and(|marker| marker.prepared == Some(true));
            if core.host_stopping() || thread.deleted.get() || !prepared || !core.serves_runtime(&thread) {
                return;
            }
            core.run_effect(&thread, retry).detach();
        })
        .unref();
        self.continuation_retry_timers.borrow_mut().insert(runtime.id.clone(), timer);
    }

    /// The user's Stop while a continuation waits to retry its start: the retry goes, its prepared marker with it, and the session stops reading
    /// `starting`. False when no continuation was waiting.
    pub(crate) async fn cancel_waiting_continuation(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<bool> {
        let Some(timer) = self.continuation_retry_timers.borrow_mut().shift_remove(&runtime.id) else { return Ok(false) };
        timer.clear();
        self.write_marker(runtime, None).await;
        self.upsert_binding(runtime, binding_status(ProviderSessionStatus::Stopped)).await;
        let session = ThreadSessionState { status: ThreadSessionStatus::Stopped, active_turn_id: None, ..self.current_session(runtime) };
        self.persist_session(runtime, session, PersistSessionOptions::default()).await?;
        let row = ActivityInput {
            kind: "runtime.warning".to_owned(),
            tone: Some(ThreadActivityTone::Info),
            summary: "Not continued after the restart".to_owned(),
            detail: Some("Stopped while the agent was waiting to be started again. Send a message to continue.".to_owned()),
            ..Default::default()
        };
        if let Err(error) = self.append_activity(runtime, row).await {
            self.logger.warn(&format!("agent-host: could not note the cancelled continuation of {}", runtime.id), Some((&error).into()));
        }
        Ok(true)
    }

    pub(crate) fn active_turn_thread_ids(self: &Rc<Self>) -> Vec<String> {
        let runtimes = self.all_runtimes().into_iter();
        runtimes.filter(|runtime| self.current_session(runtime).active_turn_id.is_some()).map(|runtime| runtime.id.clone()).collect()
    }

    pub(crate) fn background_work_thread_ids(self: &Rc<Self>) -> Vec<String> {
        let runtimes = self.all_runtimes().into_iter();
        runtimes.filter(|runtime| self.liveness.liveness(&runtime.id).is_some()).map(|runtime| runtime.id.clone()).collect()
    }
}

/// The command line a background task's launching call ran, from the folded window: the latest call row naming the task's own call (`bgshell:<taskId>`,
/// Claude's shell item) or the call its start names (`toolUseId`). `None` when no row there names one.
pub(crate) fn launch_command_of(activities: &[Rc<ThreadActivityItem>], task_id: &str) -> Option<String> {
    let payloads = || activities.iter().rev().map(|activity| &activity.payload);
    let launch_call = payloads()
        .filter(|payload| payload.get("taskId").and_then(Value::as_str) == Some(task_id))
        .find_map(|payload| payload.get("toolUseId").and_then(Value::as_str));
    let own_call = format!("bgshell:{task_id}");
    for payload in payloads() {
        let Some(call) = payload.get("toolUseId").and_then(Value::as_str) else { continue };
        if (call != own_call && Some(call) != launch_call) || payload.get("taskId").is_some() {
            continue;
        }
        let data = payload.get("data");
        let command = data.and_then(|data| data.get("command"));
        let input_command = data.and_then(|data| data.get("input")).and_then(|input| input.get("command"));
        let mut commands = [command, input_command].into_iter().flatten().filter_map(Value::as_str);
        if let Some(command) = commands.find(|command| !str16::trim(command).is_empty()) {
            return Some(if str16::len(command) > 500 { format!("{}…", str16::slice(command, 0, 500)) } else { command.to_owned() });
        }
    }
    None
}
