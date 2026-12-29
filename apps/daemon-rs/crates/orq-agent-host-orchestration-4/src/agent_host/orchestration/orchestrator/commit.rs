//! The one write path, and what a thread's head, session state, goal and binding read as (orchestrator.ts 1502–1974).
use super::state::*;
use super::*;
use super::load::advance_log_derived;
use orq_agent_host_1::agent_host::services::{AppendInput, AppendReceipt, UpsertSessionBindingInput};
use orq_agent_host_index_1::agent_host::index::{IndexedThreadMeta, ObserveInput};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::{command_rejected, thread_not_found};
use orq_agent_host_orchestration_2::agent_host::orchestration::events::{EventBuilderOptions, MakeActivityInput, make_activity};
use orq_agent_host_store_1::agent_host::store::binding::binding_resume_cursor;
use orq_agent_host_support_2::agent_host::support::deadline::GOAL_CONTINUATION_GRACE_MS;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentGoalStatus, CommandReceiptError, HistoryImportPhase, ThreadActivityAppendedPayload, ThreadSessionSetPayload, ThreadSessionStatus, TurnState,
    apply_domain_event,
};
use orq_agent_host_1::agent_host::services::AppendResult;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    DomainEvent, DomainEventBody, HistoryImportProgress, ProviderSessionBindingPatch, ThreadActivityTone, ThreadSessionState,
};
use serde_json::Map;

/// What [`Core::append_activity`] makes a row of.
#[derive(Clone, Debug, Default)]
pub(crate) struct ActivityInput {
    /// `None`: a fresh event id.
    pub id: Option<String>,
    pub kind: String,
    pub summary: String,
    pub detail: Option<String>,
    /// `None`: `error`.
    pub tone: Option<ThreadActivityTone>,
    /// Absent or null alike: the session's active turn, else none (TS's `??`).
    pub turn_id: Option<String>,
    pub request_id: Option<String>,
    /// Spread over `detail` and `requestId`.
    pub payload: Option<Map<String, Value>>,
}

/// [`Core::persist_session`]'s options.
#[derive(Clone, Debug, Default)]
pub(crate) struct PersistSessionOptions {
    pub occurred_at: Option<String>,
    /// Write the row even when the state is the one the thread has.
    pub force: bool,
    /// The cursor is the one an adapter has just answered. TS tells two sessions apart by the cursor's identity, and every adapter answers a new
    /// object: such a session is written even when it reads the same.
    pub fresh_cursor: bool,
}

impl Core {
    /// The projected head with the head-only state merged on; `None` before `thread.created`.
    pub(crate) fn head_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<Rc<ThreadHead>> {
        let head = runtime.state.borrow().head.clone()?;
        Some(self.with_head_only_state(runtime, head))
    }

    /// The head-only state, merged onto a projected head (a fork's strategy), so every head rewrite, whoever triggers it,
    /// carries it. The same `Rc` when there is none.
    pub(crate) fn with_head_only_state(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: Rc<ThreadHead>) -> Rc<ThreadHead> {
        let mut head = head;
        if let Some(marker) = &*runtime.continue_after_restart.borrow() {
            Rc::make_mut(&mut head).continue_after_restart = Some(marker.clone());
        }
        if let Some(turn) = &*runtime.crash_resumed_turn.borrow() {
            Rc::make_mut(&mut head).crash_resumed_turn = Some(turn.clone());
        }
        if let Some(wake) = &*runtime.pending_wake.borrow() {
            Rc::make_mut(&mut head).pending_wake = Some(wake.clone());
        }
        if runtime.background_work_live.get() {
            Rc::make_mut(&mut head).background_work_live = true;
        }
        if let Some(continues) = &*runtime.auto_continues.borrow() {
            Rc::make_mut(&mut head).auto_continues = Some(continues.clone());
        }
        if runtime.resume_goal_after_restart.get() {
            Rc::make_mut(&mut head).resume_goal_after_restart = true;
        }
        if runtime.goal_held_for_handover.get() {
            Rc::make_mut(&mut head).goal_held_for_handover = true;
        }
        if let Some(strategy) = runtime.fork_strategy.get() {
            Rc::make_mut(&mut head).fork_strategy = Some(strategy);
        }
        head
    }

    /// [`Self::head_of`], or `THREAD_NOT_FOUND`; `COMMAND_REJECTED` with the parse message for a thread whose log could not be read.
    pub(crate) fn require_head(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<Rc<ThreadHead>> {
        if let Some(head) = self.head_of(runtime)
            && !runtime.deleted.get()
        {
            return Ok(head);
        }
        if let Some(parse_error) = &*runtime.parse_error.borrow()
            && !runtime.deleted.get()
        {
            // The thread exists but its log could not be read: that thread alone is in error, and the message says why.
            return Err(command_rejected(format!("This thread could not be read: {parse_error}")).into());
        }
        Err(thread_not_found(&runtime.id).into())
    }

    /// Tells every subscriber, in order.
    pub(crate) fn publish(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, events: &[Rc<DomainEvent>]) {
        if events.is_empty() {
            return;
        }
        let subscribers = runtime.subscribers.borrow().clone();
        for subscriber in subscribers {
            (subscriber.on_events)(events);
        }
    }

    /// Tell the thread's streams where its history replay stands, so a resumed tab shows a loading screen rather than an empty thread. `done` ends it.
    pub(crate) fn report_history_import(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, progress: HistoryImportProgress) {
        runtime.history_import.set((progress.phase != HistoryImportPhase::Done).then_some(progress));
        let subscribers = runtime.subscribers.borrow().clone();
        for subscriber in subscribers {
            if let Some(on_history_import) = &subscriber.on_history_import {
                on_history_import(progress);
            }
        }
    }

    /// Rewrite `meta.json`. A failure is logged.
    pub(crate) async fn save_head_now(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        let Some(head) = self.head_of(runtime).filter(|_| !runtime.deleted.get()) else { return };
        runtime.events_since_head_save.set(0);
        if let Err(error) = self.store.save_head(&head).await {
            self.logger.warn(&format!("agent-host: failed to persist meta.json for {}", runtime.id), Some((&error).into()));
        }
    }

    /// The one write path. Events, their projection and (when given) the receipt land in one step, and nothing is published until they have. Runs on the
    /// thread's command queue: every caller is on it already, or is the only writer.
    ///
    /// `thread.deleted` is a log's last word: what was still queued behind it is dropped (a command is refused), or it would make the removed
    /// directory again.
    pub(crate) async fn commit(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        events: Vec<AppendableDomainEvent>,
        receipt: Option<CommitReceipt>,
    ) -> Result<AppendResult> {
        if runtime.deleted.get() && !events.is_empty() {
            return match receipt {
                Some(_) => Err(thread_not_found(&runtime.id).into()),
                None => Ok(AppendResult { seq: runtime.state.borrow().seq, ..Default::default() }),
            };
        }
        let receipt = receipt.map(|receipt| AppendReceipt {
            command_id: receipt.command_id,
            thread_id: runtime.id.clone(),
            status: receipt.status,
            accepted_at: self.clock.now_iso(),
            error: receipt.error.map(|error| CommandReceiptError { code: error.code.as_str().to_owned(), message: error.message, detail: error.detail, origin: rt::Origin::new() }),
        });
        let result = self.store.append(AppendInput { thread_id: runtime.id.clone(), events, receipt }).await?;
        // Taken out, so the fold is its lists' only holder and updates them in place.
        let mut state = std::mem::take(&mut *runtime.state.borrow_mut());
        for event in &result.events {
            state = apply_domain_event(state, event);
            if matches!(event.body, DomainEventBody::ThreadDeleted(_)) {
                runtime.deleted.set(true);
            }
        }
        *runtime.state.borrow_mut() = state;
        runtime.log_derived.set(advance_log_derived(runtime.log_derived.get(), &result.events));
        let appended = result.events.len() as i64;
        runtime.events_since_head_save.set(runtime.events_since_head_save.get() + appended);
        runtime.events_since_snapshot.set(runtime.events_since_snapshot.get() + appended);
        self.observe_index(runtime, &result);
        self.publish(runtime, &result.events);
        // Host updates: a write may end a retiring host's last live work on the thread.
        self.retirement.poke(&runtime.id);
        // Rewritten every 50 events and on every head-shaped change. A session transition always writes: the reconcile reads
        // `meta.json` alone, so a head that lagged behind the log would make a live turn look settled on the next boot.
        let head_changed = result.events.iter().any(|event| HEAD_WRITING_EVENTS.contains(&event.type_name()));
        // `state.json` on every session transition (the same head-shaped changes, a turn settling above all), so a restart right after a long
        // turn folds almost nothing; inside a long turn only once both 200 events and 30 s have passed. Never awaited: the store writes it on the
        // thread's own queue.
        let snapshot_due = head_changed
            || (runtime.events_since_snapshot.get() >= FOLD_SNAPSHOT_EVENT_INTERVAL
                && self.now_ms() - runtime.last_snapshot_at.get() >= FOLD_SNAPSHOT_MIN_INTERVAL_MS);
        // Not mid-import: the replay's chunks would each serialize the growing state; the `thread.session-set` that ends the start writes one anyway.
        if !result.events.is_empty() && snapshot_due && runtime.history_buffer.borrow().is_none() {
            self.write_fold_snapshot(runtime, result.log_bytes);
        }
        if runtime.events_since_head_save.get() >= HEAD_SAVE_EVENT_INTERVAL || head_changed {
            self.save_head_now(runtime).await;
        }
        Ok(result)
    }

    /// C: hand the index what just landed, with the byte positions the store wrote it at. Strictly after the append returned (the index may lag the log
    /// after a crash, never lead it) and never allowed to fail the command whose events are already on disk.
    pub(crate) fn observe_index(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, result: &AppendResult) {
        let Some(index) = self.index() else { return };
        let head = runtime.state.borrow().head.clone();
        let Some(head) = head.filter(|_| !result.events.is_empty()) else { return };
        index.observe(ObserveInput {
            meta: IndexedThreadMeta { thread_id: runtime.id.clone(), project_path: head.project_path.clone(), title: head.title.clone() },
            events: result.events.clone(),
            positions: result.positions.clone(),
        });
    }

    /// Append outside a command (ingestion, provider failures, reconcile), on the command queue. Answers the thread's `seq`.
    pub(crate) fn append(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, events: Vec<AppendableDomainEvent>) -> Promise<Result<i64>> {
        let (core, queued) = (self.clone(), runtime.clone());
        runtime.commands.run(move || async move {
            if events.is_empty() {
                return Ok(queued.state.borrow().seq);
            }
            core.commit(&queued, events, None).await.map(|result| result.seq)
        })
    }

    /// One activity row the host writes itself.
    pub(crate) fn append_activity(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, input: ActivityInput) -> Promise<Result<()>> {
        let created_at = self.clock.now_iso();
        let mut payload = Map::new();
        if let Some(detail) = input.detail {
            payload.insert("detail".to_owned(), detail.into());
        }
        if let Some(request_id) = input.request_id {
            payload.insert("requestId".to_owned(), request_id.into());
        }
        payload.extend(input.payload.unwrap_or_default());
        let activity = make_activity(MakeActivityInput {
            id: input.id.unwrap_or_else(|| self.ids.event_id()),
            tone: input.tone.unwrap_or(ThreadActivityTone::Error),
            activity_kind: input.kind,
            summary: input.summary,
            payload: Value::Object(payload),
            turn_id: input.turn_id.or_else(|| self.current_session(runtime).active_turn_id),
            created_at: created_at.clone(),
            status: None,
        });
        let event = self.build_event.build(
            &runtime.id,
            ThreadActivityAppendedPayload { activity: Rc::new(activity), origin: rt::Origin::new() },
            EventBuilderOptions { occurred_at: Some(created_at), ..Default::default() },
        );
        let appended = self.append(runtime, vec![event]);
        rt::spawn(async move { appended.await.map(|_| ()) })
    }

    /// Between a `/turn` command and the provider's first `turn.started` the turn exists as a **pending row**, which is adopted when the id
    /// arrives, never settled. A `ready` published in that window would settle it, so every writer's `ready` reads `starting` there.
    pub(crate) fn coerce_session_for_pending_turn(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, session: ThreadSessionState) -> ThreadSessionState {
        if session.status != ThreadSessionStatus::Ready || session.active_turn_id.is_some() {
            return session;
        }
        let has_unstarted_turn = runtime.state.borrow().turns.iter().any(|turn| turn.state == TurnState::Pending && turn.started_at.is_none());
        if has_unstarted_turn { ThreadSessionState { status: ThreadSessionStatus::Starting, ..session } } else { session }
    }

    /// Append `thread.session-set`, unless it would say what the thread already has.
    pub(crate) async fn persist_session(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        session: ThreadSessionState,
        options: PersistSessionOptions,
    ) -> Result<()> {
        let next = self.coerce_session_for_pending_turn(runtime, session);
        // TS compares cursors by reference: an object the adapter has just built is never the one the head holds, whatever it says.
        let fresh_cursor = options.fresh_cursor && next.resume_cursor.as_ref().is_some_and(|cursor| cursor.is_object() || cursor.is_array());
        // An unchanged republish is pure noise on every open stream, and it is the republish, not a real transition, that would settle the pending
        // row of a turn that has not started.
        if !options.force && !fresh_cursor && session_state_equals(&self.current_session(runtime), &next) {
            return Ok(());
        }
        let event = self.build_event.build(
            &runtime.id,
            ThreadSessionSetPayload { session: next, turn: None, origin: rt::Origin::new() },
            EventBuilderOptions { occurred_at: options.occurred_at, ..Default::default() },
        );
        self.append(runtime, vec![event]).await.map(|_| ())
    }

    /// The head's session state; `idle` with no turn before there is a head.
    pub(crate) fn current_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> ThreadSessionState {
        runtime.state.borrow().head.as_ref().map_or_else(|| ThreadSessionState::new(ThreadSessionStatus::Idle), |head| head.session.clone())
    }

    /// The provider continues the thread's active goal by itself.
    pub(crate) fn goal_continues(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: Option<&Rc<dyn AgentAdapter>>) -> bool {
        goal_status_of(runtime) == Some(AgentGoalStatus::Active) && continues_goals(adapter)
    }

    /// The thread has a provider session a goal could continue in.
    pub(crate) fn session_is_live(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead, adapter: Option<&Rc<dyn AgentAdapter>>) -> bool {
        adapter.is_some_and(|adapter| adapter.has_session(&runtime.id))
            && head.session.status != ThreadSessionStatus::Stopped
            && head.session.status != ThreadSessionStatus::Error
    }

    /// The thread's goal is held for a deploy and may go on.
    pub(crate) fn goal_held(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: Option<&Rc<dyn AgentAdapter>>) -> bool {
        // Any other status than the two `held_goal_may_go_on` takes means the goal ended, blocked or hit a limit during its final turn: nothing will
        // set it going again, so it holds nothing up.
        runtime.goal_held_for_handover.get() && continues_goals(adapter) && self.held_goal_may_go_on(runtime)
    }

    /// The held goal's status still allows a resume (it has not ended, blocked or hit a limit).
    pub(crate) fn held_goal_may_go_on(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> bool {
        // `paused` once the provider's update of the hold's pause has landed, or `active` while that update trails the pause's reply (or never came:
        // the host stopped first). Which of the two the PROVIDER holds is its own word to give: the resume asks it (`only_if_paused`).
        matches!(goal_status_of(runtime), Some(AgentGoalStatus::Paused | AgentGoalStatus::Active))
    }

    /// A paused goal set going again moments ago, whose provider has not said so yet ([`ThreadRuntime::goal_resumed_at`]).
    pub(crate) fn goal_just_resumed(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead, adapter: Option<&Rc<dyn AgentAdapter>>) -> bool {
        let Some(resumed_at) = runtime.goal_resumed_at.get() else { return false };
        continues_goals(adapter)
            && goal_status_of(runtime) == Some(AgentGoalStatus::Paused)
            && self.session_is_live(runtime, head, adapter)
            && self.now_ms() - resumed_at < GOAL_CONTINUATION_GRACE_MS
    }

    /// The goal's next turn is on its way: what `continuing` says on the summary, and what keeps a deploy waiting.
    pub(crate) fn goal_continuing_now(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead, adapter: Option<&Rc<dyn AgentAdapter>>) -> bool {
        // First: a held goal reads `paused`, and every check below would take the pause for the end of the work: the settled final turn would raise a
        // "finished" stamp and a push in the middle of a deploy. The same holds for the moment after this host resumed one, before the fold knows.
        if self.goal_held(runtime, adapter) || self.goal_just_resumed(runtime, head, adapter) {
            return true;
        }
        if !self.goal_continues(runtime, adapter) {
            return false;
        }
        if runtime.resume_goal_after_restart.get() {
            return true;
        }
        if !self.session_is_live(runtime, head, adapter) {
            return false;
        }
        if self.turn_is_active(runtime) {
            return true;
        }
        // The grace is what keeps a continuation that never starts from reading as "working" forever. Read against the clock on every call: the
        // summary poll sees it end with no event.
        self.last_continuation_point(runtime).is_some_and(|idle_since| self.now_ms() - idle_since < GOAL_CONTINUATION_GRACE_MS)
    }

    /// The latest idle point a provider continues a goal from (epoch ms).
    pub(crate) fn last_continuation_point(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<i64> {
        [self.last_turn_settled_at(runtime), runtime.session_started_at.get(), runtime.goal_resumed_at.get()].into_iter().flatten().max()
    }

    /// When the latest turn settled (epoch ms).
    pub(crate) fn last_turn_settled_at(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<i64> {
        rt::date::parse_ms(runtime.state.borrow().turns.last()?.completed_at.as_deref()?)
    }

    /// The ONE way this process writes the binding. Field-wise by construction: whatever the patch omits is left as it was persisted, so a caller that
    /// knows nothing about the cursor cannot erase it. Never fails: a binding that cannot be written costs at worst one resume.
    pub(crate) fn upsert_binding(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, patch: ProviderSessionBindingPatch) -> Promise<()> {
        let adapter = runtime.state.borrow().head.as_ref().map(|head| head.adapter);
        let adapter = adapter.or_else(|| runtime.binding.borrow().as_ref().map(|binding| binding.adapter));
        let Some(adapter) = adapter.filter(|_| !runtime.deleted.get()) else { return Promise::resolved(()) };
        let written = self.store.upsert_session_binding(UpsertSessionBindingInput { thread_id: runtime.id.clone(), adapter, patch });
        let (core, runtime) = (self.clone(), runtime.clone());
        rt::spawn(async move {
            match written.await {
                Ok(binding) => *runtime.binding.borrow_mut() = Some(binding),
                Err(error) => {
                    core.logger.warn(&format!("agent-host: failed to persist the session binding for {}", runtime.id), Some((&error).into()));
                }
            }
        })
    }

    /// The cursor to resume from: the binding's, else the head's. A binding that says "no cursor" and one that has not learned one yet read alike, which
    /// is why nothing here ever writes a null cursor.
    pub(crate) fn persisted_resume_cursor(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead) -> Option<Value> {
        binding_resume_cursor(runtime.binding.borrow().as_ref()).cloned().or_else(|| head.session.resume_cursor.clone())
    }
}

/// Two session states the timeline cannot tell apart.
pub(crate) fn session_state_equals(left: &ThreadSessionState, right: &ThreadSessionState) -> bool {
    left.status == right.status
        && left.active_turn_id == right.active_turn_id
        && left.last_error == right.last_error
        && left.provider_thread_id == right.provider_thread_id
        && left.resume_cursor == right.resume_cursor
}

/// The folded goal's status.
fn goal_status_of(runtime: &ThreadRuntime) -> Option<AgentGoalStatus> {
    runtime.state.borrow().goal.as_ref()?.as_ref().map(|goal| goal.status)
}

/// `adapter?.capabilities.goals?.continuesAcrossTurns === true`: its provider starts a goal's next turn by itself (Codex).
fn continues_goals(adapter: Option<&Rc<dyn AgentAdapter>>) -> bool {
    adapter.is_some_and(|adapter| adapter.capabilities().goals.as_ref().is_some_and(|goals| goals.continues_across_turns))
}
