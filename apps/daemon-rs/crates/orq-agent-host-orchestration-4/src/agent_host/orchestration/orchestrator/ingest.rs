//! What comes out of the adapters: the event consumption, ingestion's sink, the checkpoints on the runtime turn boundary and the provider-thread owners
//! (orchestrator.ts 6960–7341).
use super::state::*;
use super::*;
use super::commit::ActivityInput;
use orq_agent_host_1::agent_host::services::{CaptureBaselineInput, CaptureResult, CaptureTurnEndInput};
use orq_agent_host_orchestration_2::agent_host::orchestration::events::EventBuilderOptions;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CheckpointStatus, DomainEventBody, ProviderSessionBindingPatch, RuntimeEventBody, ThreadActivityTone, ThreadSessionStatus,
    ThreadTurnDiffCompletedPayload, is_historical_runtime_event, started_turns, turn_ordinal,
};
use serde_json::{Map, json};

/// [`Core::capture_baseline`]'s input.
#[derive(Clone, Debug, Default)]
pub(crate) struct BaselineInput {
    /// The turn it precedes, when it has an id.
    pub turn_id: Option<String>,
    /// The baseline's own count: the ordinal of the turn it precedes, minus one. `None`: the service derives it from the checkpoints.
    pub turn_count: Option<i64>,
}

impl Core {
    /// One activity per capture: `checkpoint.captured` when the ref landed clean, `checkpoint.capture.failed` when the capture failed **or** only the diff
    /// summary was unavailable. Never fails the turn.
    pub(crate) async fn append_capture_outcome(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        result: &CaptureResult,
        turn_id: Option<&str>,
    ) -> Result<()> {
        let failed = result.status == CheckpointStatus::Error || result.detail.is_some();
        let mut payload = Map::new();
        payload.insert("turnCount".to_owned(), json!(result.turn_count));
        payload.insert("ref".to_owned(), json!(result.r#ref));
        payload.insert("status".to_owned(), json!(result.status));
        self.append_activity(
            runtime,
            ActivityInput {
                kind: if failed { "checkpoint.capture.failed" } else { "checkpoint.captured" }.to_owned(),
                summary: if failed { "Checkpoint capture failed" } else { "Checkpoint captured" }.to_owned(),
                tone: Some(if failed { ThreadActivityTone::Error } else { ThreadActivityTone::Info }),
                detail: result.detail.clone(),
                turn_id: turn_id.map(str::to_owned),
                payload: Some(payload),
                ..Default::default()
            },
        )
        .await
    }

    /// A turn's 1-based position among the thread's started turns.
    pub(crate) fn turn_ordinal_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn_id: Option<&str>) -> Option<i64> {
        turn_ordinal(&runtime.state.borrow().turns, turn_id?)
    }

    /// The dispatch-time baseline's count: how many turns have started so far. A steer joins the RUNNING turn rather than starting one, so its
    /// baseline is that turn's own, already captured.
    pub(crate) fn dispatch_baseline_turn_count(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> i64 {
        let active_turn_id = self.current_session(runtime).active_turn_id;
        // Counting the running turn in would name its COMPLETION ref and capture it mid-turn.
        match self.turn_ordinal_of(runtime, active_turn_id.as_deref()) {
            Some(running) => running - 1,
            None => started_turns(&runtime.state.borrow().turns).len() as i64,
        }
    }

    /// Awaitable on purpose: the baseline must be "the tree as it was before the turn", so the `/turn` dispatch path waits for it. The
    /// `turn.started` call site stays fire-and-forget: by then it is only the idempotent backstop. A failure is logged.
    pub(crate) fn capture_baseline(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, input: BaselineInput) -> Promise<()> {
        let Some(head) = self.head_of(runtime) else { return Promise::resolved(()) };
        let (core, thread) = (self.clone(), runtime.clone());
        let captured = runtime.captures.run(move || async move {
            if thread.deleted.get() {
                return Ok(());
            }
            let checkpoints = thread.state.borrow().checkpoints.clone();
            let result = core
                .checkpoints
                .capture_baseline(CaptureBaselineInput {
                    thread_id: thread.id.clone(),
                    cwd: head.cwd.clone(),
                    checkpoints: Some(checkpoints),
                    turn_id: input.turn_id,
                    turn_count: input.turn_count,
                })
                .await?;
            // A non-git project skips silently, and stops the ingestion placeholder being written for it at all.
            let Some(result) = result else {
                thread.checkpoints_unavailable.set(true);
                return Ok(());
            };
            thread.checkpoints_unavailable.set(false);
            if result.status == CheckpointStatus::Error || result.detail.is_some() {
                let active_turn_id = core.current_session(&thread).active_turn_id;
                core.append_capture_outcome(&thread, &result, active_turn_id.as_deref()).await?;
            }
            Ok(())
        });
        let (core, thread) = (self.clone(), runtime.clone());
        rt::spawn(async move {
            if let Err(error) = captured.await {
                core.logger.warn(&format!("agent-host: baseline capture failed for {}", thread.id), Some((&error).into()));
            }
        })
    }

    /// `turn_count` is the completing turn's ordinal, read when the turn ended, not when the capture queue gets to it, by which time a revert may
    /// have truncated the row. `None`: the service falls back to a placeholder's count and then to its own derivation.
    pub(crate) fn capture_turn_end(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn_id: Option<&str>, turn_count: Option<i64>) {
        let Some(head) = self.head_of(runtime) else { return };
        let (core, thread, turn_id) = (self.clone(), runtime.clone(), turn_id.map(str::to_owned));
        let captured = runtime.captures.run(move || async move {
            if thread.deleted.get() {
                return Ok(());
            }
            let (assistant_message_id, checkpoints) = {
                let state = thread.state.borrow();
                let turn = state.turns.iter().find(|entry| entry.turn_id == turn_id);
                (turn.and_then(|turn| turn.assistant_message_id.clone()), state.checkpoints.clone())
            };
            let summary = core
                .checkpoints
                .capture_turn_end(CaptureTurnEndInput {
                    thread_id: thread.id.clone(),
                    cwd: head.cwd.clone(),
                    turn_id: turn_id.clone(),
                    assistant_message_id,
                    checkpoints: Some(checkpoints),
                    active_turn_id: core.current_session(&thread).active_turn_id,
                    turn_count,
                })
                .await?;
            let Some(summary) = summary else { return Ok(()) };
            // A capture that lands after a revert belongs to a turn the revert truncated; appending it raises `head.turn_count` past the target and
            // visibly undoes the rewind (the checkpoint list keeps a row with no matching turn). The guard is lifted by the next `turn.started`, so a
            // genuinely new turn, numbered `target + 1`, is never mistaken for one of these.
            if let Some(reverted_to) = thread.reverted_to.get().filter(|target| summary.turn_count > *target) {
                let detail = json!({ "threadId": thread.id, "turnCount": summary.turn_count, "revertedTo": reverted_to });
                core.logger.info("agent-host: dropping a checkpoint for a reverted turn", Some(detail.into()));
                return Ok(());
            }
            let completed = ThreadTurnDiffCompletedPayload {
                turn_count: summary.turn_count,
                turn_id: summary.turn_id.clone(),
                r#ref: summary.r#ref.clone(),
                status: summary.status,
                files: summary.files.clone(),
                assistant_message_id: summary.assistant_message_id.clone(),
                completed_at: summary.completed_at.clone(),
                origin: rt::Origin::new(),
            };
            let event = core.build_event.build(&thread.id, completed, EventBuilderOptions::default());
            core.append(&thread, vec![event]).await?;
            core.append_capture_outcome(&thread, &summary, turn_id.as_deref()).await
        });
        let (core, thread) = (self.clone(), runtime.clone());
        rt::spawn(async move {
            if let Err(error) = captured.await {
                core.logger.warn(&format!("agent-host: turn-end capture failed for {}", thread.id), Some((&error).into()));
            }
        })
        .detach();
    }

    pub(crate) fn consume(self: &Rc<Self>, adapter: Rc<dyn AgentAdapter>) -> Promise<()> {
        let core = self.clone();
        rt::spawn(async move {
            let events = adapter.events();
            loop {
                match events.next().await {
                    Ok(Some(event)) => {
                        if core.stopped.get() {
                            events.return_();
                            return;
                        }
                        if let Some(on_event_taken) = &core.options.on_event_taken {
                            on_event_taken();
                        }
                        if let Err(error) = core.consume_event(&adapter, Rc::new(event)).await {
                            core.logger.error("agent-host: failed to ingest a runtime event", Some((&error).into()));
                        }
                    }
                    Ok(None) => return,
                    Err(error) => {
                        if !core.stopped.get() {
                            core.logger.error(&format!("agent-host: {} event stream failed", adapter.id()), Some((&error).into()));
                        }
                        return;
                    }
                }
            }
        })
    }

    /// One runtime event: the liveness registry and the head-only marks first, then ingestion, then what the turn boundary owes.
    async fn consume_event(self: &Rc<Self>, adapter: &Rc<dyn AgentAdapter>, event: Rc<RuntimeEvent>) -> Result<()> {
        let runtime = self.runtime(&event.thread_id);
        self.liveness.observe(&event);
        // In the same synchronous step as the liveness drop, so no `/health` read can fall between a task's end and its pending wake.
        let wake_write = runtime.as_ref().and_then(|runtime| self.note_pending_wake(runtime, adapter, &event));
        if let Some(wake_write) = wake_write {
            wake_write.await;
        }
        let Some(runtime) = runtime else { return self.ingestion.ingest(event).await };
        if LIVENESS_EVENT_TYPES.contains(&event.event_type().as_str())
            && let Some(mark_write) = self.sync_background_work_mark(&runtime)
        {
            mark_write.await;
        }
        let historical = is_historical_runtime_event(&event);
        // For EVERY live turn. A turn the provider starts by itself (a goal's continuation, the turn Codex starts for a host `/goal`, one after a
        // create-time or a boot resume) never went through `send_turn_effect`, so nothing armed a watchdog for it: its first `turn.started`
        // does. The explicit arms stay. A replayed turn is the past and is never watched.
        let unwatched = runtime.watchdog.borrow().is_none();
        if matches!(event.body, RuntimeEventBody::TurnStarted(_)) && unwatched && !historical {
            self.watchdog_for(&runtime);
        }
        let watchdog = runtime.watchdog.borrow().clone();
        if let Some(watchdog) = watchdog {
            watchdog.observe(&event);
        }
        if matches!(event.body, RuntimeEventBody::SessionExited(_)) {
            let watchdog = runtime.watchdog.take();
            if let Some(watchdog) = watchdog {
                watchdog.stop();
            }
            runtime.bound.replace(None);
        }
        self.track_session_cursor(&runtime, &event);
        if let RuntimeEventBody::ThreadStarted(payload) = &event.body {
            self.provider_thread_owners.borrow_mut().insert(payload.provider_thread_id.clone(), event.thread_id.clone());
        }
        // `auth.status` and `account.rate-limits.updated` are not thread facts: ingestion hands them to `on_account_event`, which routes them to the
        // snapshot registry. One path, not two.
        self.ingestion.ingest(event.clone()).await?;
        // After ingestion, so the fold already holds the turn row the capture reads its `assistant_message_id` from, and the row carries the provider's
        // id, which is what places the turn in the thread's ORDER: its ordinal is the checkpoint's count.
        let turn_id = event.turn_id.as_deref();
        match &event.body {
            RuntimeEventBody::TurnStarted(_) => {
                // A new turn after a rewind legitimately advances the count past the target, so the late-capture guard ends here.
                if !historical {
                    runtime.reverted_to.set(None);
                    // Any other turn starting (the provider's own, a continuation's) means the marked turn is behind the thread.
                    let other_marked = runtime.continue_after_restart.borrow().as_ref().is_some_and(|marker| Some(marker.turn_id.as_str()) != turn_id);
                    if other_marked {
                        self.drop_continuation_marker(&runtime).await;
                    }
                    let other_resumed = runtime.crash_resumed_turn.borrow().as_ref().is_some_and(|resumed| Some(resumed.turn_id.as_str()) != turn_id);
                    if other_resumed {
                        self.drop_crash_resume(&runtime).await;
                    }
                    // boxes: a live turn's start marks a box thread's turn for its config changes.
                    if let Some(on_turn_started) = &self.options.on_turn_started {
                        let launch = runtime.launch.borrow().clone();
                        if let Err(error) = on_turn_started(TurnStartedInput { thread_id: runtime.id.clone(), launch }) {
                            self.logger.warn(&format!("agent-host: the turn-start hook failed for {}", runtime.id), Some((&error).into()));
                        }
                    }
                }
                // Backstop for turns the host did not dispatch itself (a continuation, an adapter-initiated turn). The turn id is recorded with it, so a
                // stale abort for another turn cannot mint a checkpoint later.
                let ordinal = self.turn_ordinal_of(&runtime, turn_id);
                let input = BaselineInput { turn_id: event.turn_id.clone(), turn_count: ordinal.map(|ordinal| ordinal - 1) };
                self.capture_baseline(&runtime, input).detach();
            }
            RuntimeEventBody::TurnCompleted(_) | RuntimeEventBody::TurnAborted(_) => {
                self.persist_cursor_at_turn_end(&runtime);
                // The crash-resumed turn ended: the next unexpected stop counts from one, unless the work it started runs on (host updates): a host
                // that dies under those subagents again counts on, so their revivals are bounded too. The count goes when that work ends
                // (`sync_background_work_mark`).
                let resumed = runtime.crash_resumed_turn.borrow().as_ref().is_some_and(|resumed| Some(resumed.turn_id.as_str()) == turn_id);
                if !historical && resumed && self.liveness.live_tasks(&runtime.id).is_empty() {
                    self.drop_crash_resume(&runtime).await;
                }
                self.capture_turn_end(&runtime, turn_id, self.turn_ordinal_of(&runtime, turn_id));
                // boxes: a live turn's end mirrors a box thread's transcript and config changes.
                if !historical
                    && let Some(on_turn_ended) = &self.options.on_turn_ended
                    && let Some(ended) = self.head_of(&runtime)
                {
                    let bound_cursor = runtime.bound.borrow().as_ref().and_then(|bound| bound.session.resume_cursor.clone());
                    let input = TurnEndedInput {
                        thread_id: runtime.id.clone(),
                        adapter: ended.adapter,
                        cwd: ended.cwd.clone(),
                        launch: runtime.launch.borrow().clone(),
                        resume_cursor: bound_cursor.filter(|cursor| !cursor.is_null()).or_else(|| self.persisted_resume_cursor(&runtime, &ended)),
                    };
                    if let Err(error) = on_turn_ended(input) {
                        self.logger.warn(&format!("agent-host: the turn-end hook failed for {}", runtime.id), Some((&error).into()));
                    }
                }
                // A replayed turn is the past: its questions were settled when it happened, and there is no live provider to strand.
                if !historical {
                    self.settle_stranded_questions(&runtime, turn_id).await?;
                }
            }
            _ => {}
        }
        // Host updates: every event may end a retiring host's last live work.
        self.retirement.poke(&runtime.id);
        Ok(())
    }

    /// The thread that currently owns a provider conversation, if any is live.
    pub(crate) fn owner_of_provider_thread(self: &Rc<Self>, provider_thread_id: &str) -> Option<String> {
        let owner = self.provider_thread_owners.borrow().get(provider_thread_id).cloned()?;
        // An owner whose session is gone no longer owns anything.
        let head = self.runtime(&owner).and_then(|runtime| self.head_of(&runtime));
        let live = head.is_some_and(|head| {
            !matches!(head.session.status, ThreadSessionStatus::Stopped | ThreadSessionStatus::Idle)
                && self.adapter(head.adapter).is_some_and(|adapter| adapter.has_session(&owner))
        });
        if !live {
            self.provider_thread_owners.borrow_mut().shift_remove(provider_thread_id);
            return None;
        }
        Some(owner)
    }

    pub(crate) fn release_provider_threads(self: &Rc<Self>, thread_id: &str) {
        self.provider_thread_owners.borrow_mut().retain(|_, owner| owner != thread_id);
    }

    /// Claude refreshes its cursor mid-turn; keep the bound copy current, and the binding with it. The bound copy is process state and dies with the host;
    /// the binding is the only thing the next one can read.
    pub(crate) fn track_session_cursor(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, event: &RuntimeEvent) {
        match &event.body {
            RuntimeEventBody::ThreadStarted(payload) => {
                let provider_thread_id = Some(Some(payload.provider_thread_id.clone()));
                self.upsert_binding(runtime, ProviderSessionBindingPatch { provider_thread_id, ..Default::default() }).detach();
            }
            RuntimeEventBody::SessionStarted(payload) => {
                let Some(resume) = &payload.resume else { return };
                self.upsert_binding(runtime, ProviderSessionBindingPatch { resume_cursor: Some(resume.clone()), ..Default::default() }).detach();
                if let Some(bound) = runtime.bound.borrow_mut().as_mut() {
                    bound.session.resume_cursor = Some(resume.clone());
                }
            }
            _ => {}
        }
    }

    /// A turn ending is the other moment a provider's native boundary moves, and for a turn the host did not dispatch there is no `send_turn` result to
    /// record it from. Read the adapter's live session and save the cursor before anything can checkpoint the turn.
    pub(crate) fn persist_cursor_at_turn_end(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        let adapter_id = runtime.state.borrow().head.as_ref().map(|head| head.adapter);
        let Some(adapter) = adapter_id.and_then(|adapter_id| self.adapter(adapter_id)) else { return };
        let session = adapter.list_sessions().into_iter().find(|entry| entry.thread_id == runtime.id);
        let Some(resume_cursor) = session.and_then(|session| session.resume_cursor) else { return };
        self.upsert_binding(runtime, ProviderSessionBindingPatch { resume_cursor: Some(resume_cursor), ..Default::default() }).detach();
    }

    pub(crate) fn ingestion_sink(self: &Rc<Self>, thread_id: &str, events: Vec<AppendableDomainEvent>) -> Promise<Result<()>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        rt::spawn(async move {
            if events.is_empty() {
                return Ok(());
            }
            // Host updates: a released thread's late rows (its closed session's last words) belong to no one here; the next host writes the
            // thread from its own session.
            if core.ownership.is_foreign(&thread_id) {
                let detail = json!({ "threadId": thread_id, "events": events.len() });
                core.logger.info("agent-host: dropping rows of a thread another host owns", Some(detail.into()));
                return Ok(());
            }
            let runtime = match core.runtime(&thread_id) {
                Some(runtime) => runtime,
                None => core.load_runtime(&thread_id).await?,
            };
            // A deleted chat's late rows have no log to go to; writing them would make its directory again.
            if runtime.state.borrow().head.is_none() && runtime.parse_error.borrow().is_none() {
                return Ok(());
            }
            // The pending-turn rule is the host's, not any one writer's: an adapter that reports `ready` while a turn start is in flight must not settle
            // the row the command opened. Nor is a closure the host already wrote written twice (`repeats_host_closure`).
            let mut guarded = Vec::with_capacity(events.len());
            for mut event in events {
                if core.repeats_host_closure(&runtime, &event) {
                    continue;
                }
                if let DomainEventBody::ThreadSessionSet(payload) = &mut event.body {
                    payload.session = core.coerce_session_for_pending_turn(&runtime, payload.session.clone());
                }
                guarded.push(event);
            }
            let chunk = {
                let mut history_buffer = runtime.history_buffer.borrow_mut();
                match history_buffer.as_mut() {
                    None => guarded,
                    Some(buffer) => {
                        buffer.append(&mut guarded);
                        if buffer.len() < HISTORY_IMPORT_CHUNK {
                            return Ok(());
                        }
                        std::mem::take(buffer)
                    }
                }
            };
            core.append(&runtime, chunk).await.map(drop)
        })
    }
}
