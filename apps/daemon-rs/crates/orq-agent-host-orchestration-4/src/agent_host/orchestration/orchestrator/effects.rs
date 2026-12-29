//! Effects: provider work, serialised per thread after the command's receipt landed (orchestrator.ts 2822–3635).
use super::state::*;
use super::*;
use super::commit::{ActivityInput, PersistSessionOptions};
use super::ingest::BaselineInput;
use orq_adapters_1::agent_host::adapters::attachment_lines::attached_file_line;
use orq_agent_host_1::agent_host::services::{PruneAboveInput, PruneAttachmentsInput};
use orq_agent_host_boxes_1::agent_host::adapter::{SendTurnInput, UserInputResponseOptions};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::invalid_command;
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::with_fork_handoff;
use orq_agent_host_orchestration_2::agent_host::orchestration::events::{EventBuilderOptions, describe_failure};
use orq_agent_host_orchestration_2::agent_host::orchestration::turn_watchdog::{
    StalledTurn, TurnWatchdogOptions, create_turn_watchdog, stalled_turn_message,
};
use orq_agent_host_orchestration_3::agent_host::orchestration::session_policy::BoundSessionShape;
use orq_agent_host_support_1::agent_host::host_protocol::COMPACTION_FAILED_MESSAGE;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentGoalStatus, GOAL_COMMAND_FAILED_ACTIVITY_KIND, GOAL_STATUS_ACTIVITY_KIND, MAX_TURN_FILE_BYTES, MAX_TURN_IMAGE_BYTES,
    ProviderSessionBindingPatch, ProviderSessionStatus, ThreadActivityTone, ThreadLineageRelation, ThreadRevertedPayload, ThreadSessionState, ThreadSessionStatus, TurnState, UserInputResponseMode, started_turns,
};
use rt::str16::{trim, trim_end};
use serde_json::json;

/// What a card or an interrupt answers when no provider session serves the thread.
const NO_BOUND_SESSION: &str = "No active provider session is bound to this thread.";
use indexmap::IndexSet;
use orq_agent_host_boxes_1::agent_host::adapter::{ApprovalResponseOptions, GoalCommandOptions, HostGoalCommand, RollbackTarget};
use orq_agent_host_orchestration_2::agent_host::orchestration::turn_watchdog::TurnWatchdog;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, AttachmentRef, UserInputQuestion};
use orq_config_3::config_pkg::ForkHandoffRecord;
use serde_json::Map;

/// By question id: the files an answer carries.
pub(crate) type AttachmentsByQuestionId = IndexMap<String, Vec<AttachmentRef>>;

impl Core {
    /// The thread's stall watchdog, made on first use. Its closures hold a `Weak` of the core and of the runtime.
    pub(crate) fn watchdog_for(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Rc<TurnWatchdog> {
        if let Some(watchdog) = &*runtime.watchdog.borrow() {
            return watchdog.clone();
        }
        let watched = Rc::downgrade(runtime);
        let goals = Rc::downgrade(runtime);
        let stalled = Rc::downgrade(runtime);
        let core = self.weak();
        let watchdog = create_turn_watchdog(TurnWatchdogOptions {
            thread_id: runtime.id.clone(),
            clock: self.clock.clone(),
            // A card the user holds is never a stall, an earlier turn's included (a question whose asker outlived its turn rides none, and the
            // watchdog's own per-turn pause forgets it when that turn ends). Only a card that blocks the provider: a message-mode question parks
            // nothing, an ordinary message answers it, so it pauses no later turn.
            waiting_on_user: Some(Rc::new(move || {
                let Some(runtime) = watched.upgrade() else { return false };
                let state = runtime.state.borrow();
                !state.pending.approvals.is_empty()
                    || state.pending.user_inputs.iter().any(|question| question.response_mode != Some(UserInputResponseMode::Message))
            })),
            // For every adapter: an active goal can be silent far past a turn's idle window (Grok's verifiers), so the window is the
            // goal's.
            is_goal_active: Some(Rc::new(move || {
                goals.upgrade().is_some_and(|runtime| {
                    runtime.state.borrow().goal.as_ref().and_then(Option::as_ref).is_some_and(|goal| goal.goal.status == AgentGoalStatus::Active)
                })
            })),
            on_stalled: Rc::new(move |turn| {
                let (Some(core), Some(runtime)) = (core.upgrade(), stalled.upgrade()) else { return };
                let task = {
                    let (core, runtime) = (core.clone(), runtime.clone());
                    effect(move || async move { core.cancel_stalled_turn(&runtime, turn).await })
                };
                core.run_effect(&runtime, task).detach();
            }),
        });
        *runtime.watchdog.borrow_mut() = Some(watchdog.clone());
        watchdog
    }

    /// A turn the watchdog gave up on: cancelled, one row, and settled as failed.
    async fn cancel_stalled_turn(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn: StalledTurn) -> Result<()> {
        let StalledTurn { thread_id, turn_id, elapsed_ms, window_ms } = turn;
        let message = stalled_turn_message(elapsed_ms, window_ms);
        if let Some(adapter) = self.head_of(runtime).and_then(|head| self.adapter(head.adapter)) {
            if let Some(interrupted) = &self.options.on_turn_interrupt {
                interrupted(&thread_id);
            }
            if let Err(error) = adapter.interrupt_turn(&thread_id, Some(&turn_id)).await {
                self.logger.warn("agent-host: failed to cancel a stalled turn", Some((&error).into()));
            }
        }
        let row = ActivityInput {
            kind: "runtime.error".to_owned(),
            summary: "Turn cancelled after inactivity".to_owned(),
            detail: Some(message.clone()),
            turn_id: Some(turn_id),
            ..Default::default()
        };
        self.append_activity(runtime, row).await?;
        // Settled as failed: the fold settles a turn from the session status.
        self.persist_session_error(runtime, message).await
    }

    /// The session's error state, with no turn running.
    async fn persist_session_error(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, last_error: String) -> Result<()> {
        let session = self.current_session(runtime).failed(last_error);
        self.persist_session(runtime, session, PersistSessionOptions::default()).await
    }

    /// Run `task` on the thread's effect queue, counted in flight. Dropped for a runtime this host no longer serves; a failure is logged.
    pub(crate) fn run_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, task: EffectTask) -> Promise<()> {
        self.track_effect(runtime, runtime.effects.run(self.while_served(runtime, task)))
    }

    /// The user's Stop, an interrupt or the session's end: [`Self::enqueue_stop`], as an effect.
    pub(crate) fn run_stop_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, stop: EffectTask) -> Promise<()> {
        self.track_effect(runtime, self.enqueue_stop(runtime, self.while_served(runtime, stop)))
    }

    fn while_served(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, task: EffectTask) -> EffectTask {
        let (core, runtime) = (self.clone(), runtime.clone());
        effect(move || async move {
            // A timer or a late answer still holding a runtime this host let go of (released, deleted, replaced) runs nothing: no provider work
            // for a thread it does not serve.
            if !core.serves_runtime(&runtime) {
                core.logger.info(
                    "agent-host: dropping provider work of a thread this host no longer serves",
                    Some(json!({ "threadId": runtime.id }).into()),
                );
                return Ok(());
            }
            task().await
        })
    }

    /// A compaction holds the effect queue until the provider is done, minutes later, so a Stop runs beside it as soon as the provider was asked;
    /// without one it takes its turn on the queue. What the user queued before the Stop is cancelled; a message sent after it waits for both.
    pub(crate) fn enqueue_stop(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, stop: EffectTask) -> Promise<Result<()>> {
        let queued = runtime.queued_turns.take();
        let (core, on) = (self.clone(), runtime.clone());
        let stopping = move || async move {
            core.cancel_turns(&on, queued, "Context compaction was interrupted. Send this message again to continue.").await?;
            stop().await
        };
        let compaction = runtime.compacting.borrow().clone();
        let Some(compaction) = compaction else { return runtime.effects.run(stopping) };
        compaction.stopped.set(true);
        let asked = compaction.asked.promise();
        compaction.stops.run(move || async move {
            asked.await;
            stopping().await
        })
    }

    fn track_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, running: Promise<Result<()>>) -> Promise<()> {
        let (core, thread_id) = (self.clone(), runtime.id.clone());
        let settled = rt::spawn(async move {
            if let Err(error) = running.await {
                core.logger.error(&format!("agent-host: effect failed for {thread_id}"), Some((&error).into()));
            }
        });
        // Counted in flight (host updates): a retiring host never releases a thread under it.
        self.ownership.track(&runtime.id, settled)
    }

    /// Host updates: this runtime is the one this host serves the thread with: still published, the thread owned. Every provider start
    /// checks it, so no stale runtime can ever start a CLI beside the one another host resumed.
    pub(crate) fn serves_runtime(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> bool {
        self.runtime(&runtime.id).is_some_and(|served| Rc::ptr_eq(&served, runtime)) && !self.ownership.is_foreign(&runtime.id)
    }

    /// A transcript-handoff fork's record, read once per runtime ([`ThreadRuntime::fork_handoff`]).
    pub(crate) async fn fork_handoff_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead) -> Result<Option<ForkHandoffRecord>> {
        if head.lineage.as_ref().is_none_or(|lineage| lineage.relation != ThreadLineageRelation::Fork) {
            return Ok(None);
        }
        let unread = runtime.fork_handoff.borrow().is_none();
        if unread {
            let loaded = self.fork_handoffs.load(&runtime.id).await?;
            *runtime.fork_handoff.borrow_mut() = Some(loaded);
        }
        Ok(runtime.fork_handoff.borrow().clone().flatten())
    }

    /// Keep the handoff record (delivered or owed again) in memory and on disk. A failed write is logged.
    pub(crate) async fn save_fork_handoff(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, record: ForkHandoffRecord) {
        record.note_keys();
        *runtime.fork_handoff.borrow_mut() = Some(Some(record.clone()));
        if let Err(error) = self.fork_handoffs.save(&runtime.id, &record).await {
            self.logger.warn(&format!("agent-host: could not record the fork handoff of {}", runtime.id), Some((&error).into()));
        }
    }

    /// The conversation a transcript-handoff fork still owes its provider: not yet delivered, or delivered by a turn that FAILED (the provider may never
    /// have taken it in).
    pub(crate) async fn pending_fork_handoff(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead) -> Result<Option<String>> {
        // Only a fork the host could not fork natively has one. A turn that carried it marks it delivered: kept for the child's lifetime, not deleted (it
        // lives in the child's own thread directory and goes with it). When that turn FAILED the next message carries it again (a Stop's turn did reach
        // the provider, and is not resent); a rewind that drops the turn re-arms it (`rearm_rewound_fork_handoff`).
        let Some(mut record) = self.fork_handoff_of(runtime, head).await? else { return Ok(None) };
        let Some(delivered) = record.delivered_turn_id.take() else { return Ok(Some(record.transcript)) };
        let failed = runtime
            .state
            .borrow()
            .turns
            .iter()
            .find(|turn| turn.turn_id.as_deref() == Some(&*delivered))
            .is_some_and(|carrier| carrier.state == TurnState::Failed);
        if !failed {
            return Ok(None);
        }
        let transcript = record.transcript.clone();
        self.save_fork_handoff(runtime, record).await;
        Ok(Some(transcript))
    }

    /// A rewind dropped the turn that carried the handoff: the provider no longer has it.
    pub(crate) async fn rearm_rewound_fork_handoff(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        dropped_turn_ids: &IndexSet<String>,
    ) -> Result<()> {
        let Some(mut record) = self.fork_handoff_of(runtime, head).await? else { return Ok(()) };
        if record.delivered_turn_id.take().is_some_and(|delivered| dropped_turn_ids.contains(&delivered)) {
            self.save_fork_handoff(runtime, record).await;
        }
        Ok(())
    }

    /// `/turn`: the baseline, the session, the handoff, the send. A refusal becomes a timeline row and settles the pending turn.
    pub(crate) async fn send_turn_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn: QueuedTurn) -> Result<()> {
        let Some(head) = self.head_of(runtime) else { return Ok(()) };
        // Every path that sends (a direct turn, a steer, a turn queued behind a compaction, a message-mode answer) lands here, so this is where each
        // attachment is resolved and held to its bounds, checked against the file the host
        // STAT'd. A refusal is a timeline row, and nothing is captured, started or sent for it.
        let attachments = match self.resolve_turn_attachments(&runtime.id, &turn.attachments).await {
            Ok(attachments) => attachments,
            Err(error) => {
                let rejected = ActivityInput {
                    kind: "provider.turn.start.failed".to_owned(),
                    summary: "Attachment rejected".to_owned(),
                    detail: Some(describe_failure(&error)),
                    request_id: Some(turn.message_id),
                    ..Default::default()
                };
                return self.append_activity(runtime, rejected).await;
            }
        };
        // The pre-turn baseline, BEFORE the session is ensured and before the provider is asked (T3 captures it from the domain turn-start for the
        // same reason). Waiting on `turn.started` would fold everything the agent writes in the meantime, and anything a provider writes on session
        // start, into the baseline, and the turn's numstat would under-report it.
        let baseline = BaselineInput { turn_id: None, turn_count: Some(self.dispatch_baseline_turn_count(runtime)) };
        self.capture_baseline(runtime, baseline).await;
        // A new turn, not a steer into a running one, means the thread moved on from any turn a `/stop` marked: the marker goes before the session is
        // ensured, so a crash while it starts can never continue the old turn in this one's place.
        if self.current_session(runtime).active_turn_id.is_none() {
            self.drop_continuation_marker(runtime).await;
            self.drop_crash_resume(runtime).await;
        }
        if let Err(error) = self.ensure_session(runtime, EnsureSessionOptions { pending_turn_start: true, rewind: None }).await {
            if self.host_stopping() {
                return Ok(()); // As for the send below.
            }
            return self.turn_start_failed(runtime, &turn.message_id, &error).await;
        }

        let adapter = self.adapter_for(head.adapter)?;
        // A transcript-handoff fork hands the provider the parent's conversation with its first ordinary message, on the wire only:
        // the timeline's message is what the user typed.
        let handoff = self.pending_fork_handoff(runtime, &head).await?;
        let input = handoff.and_then(|handoff| with_fork_handoff(&turn.input, &handoff));
        let message_id = turn.message_id.clone();
        if let Err(error) = self.hand_turn(runtime, &adapter, turn, attachments, input).await {
            // The stop itself tore the send down: the teardown's own rows and the next host's reconcile settle the turn.
            if self.host_stopping() {
                return Ok(());
            }
            // `ensure_session` persisted `starting` for the pending turn start. The provider produced no frames, so nothing else will ever settle it:
            // left alone the tab spins on "starting" forever, `/compact` is refused by its `status == starting` guard and the error-state recovery
            // carve-out (`/session/stop`, `/revert`) does not apply either.
            return self.turn_start_failed(runtime, &message_id, &error).await;
        }
        Ok(())
    }

    /// The provider refused the session or the turn: one row, and the pending turn settled as failed.
    async fn turn_start_failed(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, message_id: &str, error: &Error) -> Result<()> {
        let detail = describe_failure(error);
        let failed = ActivityInput {
            kind: "provider.turn.start.failed".to_owned(),
            summary: "Provider turn start failed".to_owned(),
            detail: Some(detail.clone()),
            request_id: Some(message_id.to_owned()),
            ..Default::default()
        };
        self.append_activity(runtime, failed).await?;
        self.persist_session_error(runtime, detail).await
    }

    /// The send itself and what the provider's answer is recorded as. `handed`: the input with a fork's handoff in front of it.
    async fn hand_turn(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        adapter: &Rc<dyn AgentAdapter>,
        turn: QueuedTurn,
        attachments: Vec<AttachmentRef>,
        handed: Option<String>,
    ) -> Result<()> {
        let carries_handoff = handed.is_some();
        let sending = adapter.send_turn(SendTurnInput {
            thread_id: runtime.id.clone(),
            input: handed.unwrap_or(turn.input),
            // Each carries the STAT'd size; the adapter names in an `Attached files:` block whatever it does not ingest natively.
            attachments,
            model_selection: turn.model_selection,
            interaction_mode: turn.interaction_mode,
            continuation: None,
        });
        let result = sending.await?;
        let record = runtime.fork_handoff.borrow().clone().flatten();
        if carries_handoff && let Some(record) = record {
            // The provider has it now: not sent again unless this turn fails or a rewind drops it (`pending_fork_handoff`).
            self.save_fork_handoff(runtime, ForkHandoffRecord { delivered_turn_id: Some(result.turn_id.clone()), ..record }).await;
        }
        if let Some(bound) = &mut *runtime.bound.borrow_mut() {
            bound.session.status = ProviderSessionStatus::Running;
            bound.session.active_turn_id = Some(result.turn_id.clone());
            if result.resume_cursor.is_some() {
                bound.session.resume_cursor.clone_from(&result.resume_cursor);
            }
        }
        // Persisted every time, not only when it changed, into the binding first, because that is the copy a restart
        // reads.
        let patch = ProviderSessionBindingPatch {
            status: Some(ProviderSessionStatus::Running),
            resume_cursor: result.resume_cursor.clone(),
            ..Default::default()
        };
        self.upsert_binding(runtime, patch).await;
        let fresh_cursor = result.resume_cursor.is_some();
        let mut session = ThreadSessionState {
            status: ThreadSessionStatus::Running,
            active_turn_id: Some(result.turn_id),
            ..self.current_session(runtime)
        };
        if let Some(resume_cursor) = result.resume_cursor {
            session.set_resume_cursor(resume_cursor);
        }
        self.persist_session(runtime, session, PersistSessionOptions { fresh_cursor, ..Default::default() }).await?;
        self.watchdog_for(runtime);
        Ok(())
    }

    /// These messages queued behind a compaction are not sent; one row each says why.
    async fn cancel_turns(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turns: Vec<QueuedTurn>, detail: &str) -> Result<()> {
        for turn in turns {
            let unsent = ActivityInput {
                kind: "provider.turn.start.failed".to_owned(),
                summary: "Queued message was not sent".to_owned(),
                detail: Some(detail.to_owned()),
                request_id: Some(turn.message_id),
                ..Default::default()
            };
            self.append_activity(runtime, unsent).await?;
        }
        Ok(())
    }

    /// Send what queued behind the compaction, in order.
    pub(crate) async fn drain_queued_turns(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        // Ordered replay, one awaited at a time (*T3: `ProviderCommandReactor.ts:327-370`*). A thread deleted during its compaction sends nothing.
        while runtime.compacting.borrow().is_none() && self.serves_runtime(runtime) {
            let next = {
                let mut queued = runtime.queued_turns.borrow_mut();
                if queued.is_empty() { None } else { Some(queued.remove(0)) }
            };
            let Some(turn) = next else { break };
            self.send_turn_effect(runtime, turn).await?;
        }
        Ok(())
    }

    /// `/compact`, then the messages that queued behind it.
    pub(crate) async fn compact_effect(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        message_id: String,
        compaction: &RunningCompaction,
    ) -> Result<()> {
        let mut compacted: Result<()> = async {
            self.ensure_session(runtime, EnsureSessionOptions { pending_turn_start: true, rewind: None }).await?;
            self.compact_unless_stopped(runtime, compaction).await
        }
        .await;
        compaction.asked.resolve(());
        compaction.stops.drain().await;
        *runtime.compacting.borrow_mut() = None;
        if compacted.is_ok() {
            compacted = self.drain_queued_turns(runtime).await;
        }
        let Err(error) = compacted else { return Ok(()) };
        let failed = ActivityInput {
            kind: "provider.turn.start.failed".to_owned(),
            summary: "Context compaction failed".to_owned(),
            detail: Some(describe_failure(&error)),
            request_id: Some(message_id),
            ..Default::default()
        };
        self.append_activity(runtime, failed).await?;
        // A queued message is never silently dropped and never sent into a conversation that was not compacted.
        let queued = runtime.queued_turns.take();
        self.cancel_turns(runtime, queued, COMPACTION_FAILED_MESSAGE).await
    }

    async fn compact_unless_stopped(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, compaction: &RunningCompaction) -> Result<()> {
        if !compaction.stopped.get() {
            let head = self.require_head(runtime)?;
            let adapter = self.adapter_for(head.adapter)?;
            let compacting = adapter.compact(&runtime.id);
            compaction.asked.resolve(());
            if let Err(error) = compacting.await {
                if !compaction.stopped.get() {
                    return Err(error);
                }
                // How the provider reports the Stop, not a failure of the compaction.
                let detail = json!({ "threadId": runtime.id, "error": describe_failure(&error) });
                self.logger.info("agent-host: a stopped compaction ended", Some(detail.into()));
            }
            if !compaction.stopped.get() {
                return Ok(());
            }
            // Grok and Antigravity answer once the compaction's turn has begun, so it may have opened after the Stop looked for a turn to interrupt.
            // Codex may answer before its turn begins: its adapter keeps the Stop until then.
            compaction.stops.drain().await;
            let session = adapter.list_sessions().into_iter().find(|entry| entry.thread_id == runtime.id);
            if let Some(turn_id) = session.and_then(|session| session.active_turn_id) {
                return self.interrupt_turn_now(runtime, &adapter, Some(&turn_id)).await;
            }
        }
        // No turn runs, so no frame of the provider settles the `starting` that `ensure_session` persisted.
        let session = self.current_session(runtime);
        if session.status == ThreadSessionStatus::Starting {
            let ready = ThreadSessionState { status: ThreadSessionStatus::Ready, ..session };
            self.persist_session(runtime, ready, PersistSessionOptions::default()).await?;
        }
        Ok(())
    }

    /// `/goal …` through the provider's goal command; its words, or its failure, become a row.
    pub(crate) async fn goal_command_effect(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        command: HostGoalCommand,
        goal_options: GoalCommandOptions,
    ) -> Result<()> {
        // The session is ensured first, exactly as a turn ensures it: after a host restart or a crash the thread has no live provider until
        // something starts one. The result is at most one row, never an HTTP error and never the session's error state: the command was already recorded,
        // and a refused goal command leaves the conversation usable. The goal ITSELF moves only through the adapter's `thread.goal.updated` events.
        let Some(head) = self.head_of(runtime) else { return Ok(()) };
        // The user wins: their own goal command takes a deploy's hold back, resuming nothing: the command below then does exactly what it says
        // (a `/goal resume` sets the goal going again, and the drain waits for it as it did before holds existed). Except `status`, which acts on
        // nothing: a read must not cancel the resume the hold's row promised.
        if command != HostGoalCommand::Status && self.release_goal_hold_for_user(runtime) {
            self.save_head_now(runtime).await;
        }
        let ran: Result<()> = async {
            let adapter = self.adapter_for(head.adapter)?;
            if !adapter.methods().goal_command {
                return Err(Error::new(format!("{} cannot run goal commands.", head.adapter)));
            }
            self.ensure_session(runtime, EnsureSessionOptions::default()).await?;
            let resuming = command == HostGoalCommand::Resume;
            let result = adapter.goal_command(&runtime.id, command, goal_options).await?;
            let worded = !result.summary.is_empty();
            if resuming && !worded {
                // The provider's own `active` update trails this answer, and until it lands the fold still reads `paused`: the same moment
                // a host resume leaves (`goal_just_resumed`): no "finished", and a Stop then still pauses the goal.
                runtime.goal_resumed_at.set(Some(self.now_ms()));
            }
            if worded {
                let said = ActivityInput {
                    kind: GOAL_STATUS_ACTIVITY_KIND.to_owned(),
                    tone: Some(ThreadActivityTone::Info),
                    summary: result.summary,
                    ..Default::default()
                };
                self.append_activity(runtime, said).await?;
            }
            Ok(())
        }
        .await;
        let Err(error) = ran else { return Ok(()) };
        let failed = ActivityInput {
            kind: GOAL_COMMAND_FAILED_ACTIVITY_KIND.to_owned(),
            tone: Some(ThreadActivityTone::Error),
            summary: "Goal command failed".to_owned(),
            detail: Some(describe_failure(&error)),
            ..Default::default()
        };
        self.append_activity(runtime, failed).await
    }

    /// Pause a goal the provider would continue after the Stop.
    pub(crate) async fn pause_continuing_goal(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        adapter: &Rc<dyn AgentAdapter>,
        resume_in_flight: bool,
    ) -> Result<()> {
        // FIRST, before any open card is cancelled. On Codex a `cancel` ends the turn by itself, and a goal still active starts the
        // next turn at once, before the adapter's own pause-then-interrupt inside `interrupt_turn` gets to run. The adapter skips its own pause only once
        // this pause's notification has reached it; when the notification trails the reply it pauses a second time: harmless, the goal is already paused.
        //
        // A courtesy in front of the interrupt, never a gate on it: bounded, and a failure or a timeout is logged and the Stop goes on. No row either way:
        // the user asked to stop, and the goal's own update tells the timeline it is paused.
        //
        // `resume_in_flight`: the goal was set going again a moment ago (`goal_just_resumed`) and the fold, still reading `paused`, has not
        // heard of it yet: it is paused all the same, or the provider starts its next turn as soon as its own update lands.
        if !adapter.methods().goal_command || (!resume_in_flight && !self.goal_pause_applies(runtime, adapter)) {
            return Ok(());
        }
        let pausing = adapter.goal_command(&runtime.id, HostGoalCommand::Pause, GoalCommandOptions::default());
        let deadline = DeadlineOptions::new(format!("goal-pause:{}", adapter.id()), AGENT_HOST_DEADLINES.goal_pause_ms);
        if let Err(error) = with_deadline(pausing, deadline).await {
            self.logger.warn(
                &format!("agent-host: could not pause {}'s goal before a Stop", runtime.id),
                Some(json!({ "threadId": runtime.id, "error": describe_failure(&error) }).into()),
            );
        }
        Ok(())
    }

    /// The adapter has a goal command and the thread an active goal it continues.
    pub(crate) fn goal_pause_applies(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: &Rc<dyn AgentAdapter>) -> bool {
        adapter.methods().goal_command && self.goal_continues(runtime, Some(adapter))
    }

    /// No message of the user opened this turn.
    pub(crate) fn is_provider_initiated_turn(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn_id: &str) -> bool {
        // Started by no user message: a goal's continuation, a turn after a resume. A turn row that cannot be found is treated as the user's, and
        // protected.
        let state = runtime.state.borrow();
        state.turns.iter().find(|turn| turn.turn_id.as_deref() == Some(turn_id)).is_some_and(|turn| turn.user_message_id.is_none())
    }

    /// Cards first, then the provider; a refusal is a row, never an HTTP error.
    pub(crate) async fn interrupt_turn_now(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        adapter: &Rc<dyn AgentAdapter>,
        turn_id: Option<&str>,
    ) -> Result<()> {
        self.settle_pending_requests(runtime).await?;
        if let Some(interrupted) = &self.options.on_turn_interrupt {
            interrupted(&runtime.id);
        }
        match adapter.interrupt_turn(&runtime.id, turn_id).await {
            Ok(()) => {
                let watchdog = runtime.watchdog.borrow().clone();
                if let Some(watchdog) = watchdog {
                    watchdog.stop();
                }
                Ok(())
            }
            Err(error) => self.append_activity(runtime, interrupt_failed(describe_failure(&error), turn_id)).await,
        }
    }

    /// Stop a continuing goal: paused first, then the turn it runs interrupted, so no next one starts in between.
    pub(crate) async fn stop_continuing_goal(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        adapter: &Rc<dyn AgentAdapter>,
        turn_id: Option<&str>,
        resume_in_flight: bool,
    ) -> Result<()> {
        // The goal is paused first, then the turn to stop is read AGAIN: the provider may have ended the Stop's turn and started its next goal
        // turn before the Stop, or while the pause was being asked:
        // - no turn named, or the named turn still running: it is interrupted, as any Stop interrupts;
        // - the named turn is over: the staleness guard's case. The turn running now is interrupted when the provider started it by itself (no user
        //   message behind it), and left alone when the user started it: the guard's protection of the user's own next turn holds. With nothing running,
        //   the pause was the whole Stop.
        // Either way in the normal order: pause, then cards, then the interrupt.
        self.pause_continuing_goal(runtime, adapter, resume_in_flight).await?;
        let active_turn_id = self.current_session(runtime).active_turn_id;
        if turn_id.is_none() || active_turn_id.as_deref() == turn_id {
            return self.interrupt_turn_now(runtime, adapter, turn_id).await;
        }
        if let Some(active_turn_id) = active_turn_id
            && self.is_provider_initiated_turn(runtime, &active_turn_id)
        {
            return self.interrupt_turn_now(runtime, adapter, Some(&active_turn_id)).await;
        }
        Ok(())
    }

    /// `/interrupt`: settle, then interrupt. `housekeeping`: a stop that is not the user's own (`cascade: false`).
    pub(crate) async fn interrupt_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn_id: Option<String>, housekeeping: bool) -> Result<()> {
        // A goal set going again a moment ago (a held goal this host released, or the user's own `/goal resume`) reads `paused` until the
        // provider's own update lands, and a Stop in that moment must pause it all the same. Read before the release below forgets the resume.
        let resume_in_flight =
            self.head_of(runtime).is_some_and(|head| self.goal_just_resumed(runtime, &head, self.adapter(head.adapter).as_ref()));
        // The user wins: a Stop takes a deploy's hold back and resumes nothing. The held goal is paused already (`goal_pause_applies` reads
        // false below), so what follows is an ordinary interrupt of whatever runs.
        if self.release_goal_hold_for_user(runtime) {
            self.save_head_now(runtime).await;
        }
        // Host updates: a continuation waiting to retry its start runs nothing to interrupt: the Stop takes it back instead.
        if self.cancel_waiting_continuation(runtime).await? {
            return Ok(());
        }
        let turn_id = turn_id.as_deref();
        let session = self.current_session(runtime);
        let live = self
            .head_of(runtime)
            .and_then(|head| self.adapter(head.adapter))
            .filter(|adapter| adapter.has_session(&runtime.id) && session.status != ThreadSessionStatus::Stopped);
        if let Some(adapter) = &live
            && (self.goal_pause_applies(runtime, adapter) || resume_in_flight)
        {
            return self.stop_continuing_goal(runtime, adapter, turn_id, resume_in_flight).await;
        }
        // Interrupt is turn-scoped: a Stop the client aimed at a turn that is no longer the active one must not kill the next turn. Enforced here so
        // no adapter can forget it.
        if turn_id.is_some() && session.active_turn_id.is_some() && session.active_turn_id.as_deref() != turn_id {
            self.logger.debug(
                "agent-host: dropping a stale interrupt",
                Some(json!({ "threadId": runtime.id, "turnId": turn_id, "activeTurnId": session.active_turn_id }).into()),
            );
            return Ok(());
        }
        let Some(adapter) = live else {
            // Orquester's own interrupt (`cascade: false`) found nothing left to stop (the busy switch's second one, after the first ended the session):
            // its job is done, not failed.
            if housekeeping {
                return Ok(());
            }
            // Against a thread with no bound session, or one already stopped, the host appends an activity rather than answering an HTTP error.
            return self.append_activity(runtime, interrupt_failed(NO_BOUND_SESSION.to_owned(), turn_id)).await;
        };
        self.interrupt_turn_now(runtime, &adapter, turn_id).await
    }

    /// Hand an approval's answer to the provider; a failure is a row that reopens the card.
    pub(crate) async fn approval_effect(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        request_id: String,
        decision: ApprovalDecision,
        response_options: Option<ApprovalResponseOptions>,
    ) -> Result<()> {
        let failed = |detail: String| ActivityInput {
            kind: "provider.approval.respond.failed".to_owned(),
            summary: "Provider approval response failed".to_owned(),
            detail: Some(detail),
            request_id: Some(request_id.clone()),
            ..Default::default()
        };
        let adapter = self.head_of(runtime).and_then(|head| self.adapter(head.adapter)).filter(|adapter| adapter.has_session(&runtime.id));
        let Some(adapter) = adapter else {
            return self.append_activity(runtime, failed(NO_BOUND_SESSION.to_owned())).await;
        };
        let answering = adapter.respond_to_approval(&runtime.id, &request_id, decision, response_options.unwrap_or_default());
        match answering.await {
            Ok(()) => Ok(()),
            Err(error) => self.append_activity(runtime, failed(describe_failure(&error))).await,
        }
    }

    /// Hand a blocking question's answers to the provider; a failure is a row that reopens the card.
    pub(crate) async fn answer_effect(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        request_id: String,
        answers: Map<String, Value>,
        attachments_by_question_id: Option<AttachmentsByQuestionId>,
    ) -> Result<()> {
        let failed = |detail: String| ActivityInput {
            kind: "provider.user-input.respond.failed".to_owned(),
            summary: "Provider question response failed".to_owned(),
            detail: Some(detail),
            request_id: Some(request_id.clone()),
            ..Default::default()
        };
        let adapter = self.head_of(runtime).and_then(|head| self.adapter(head.adapter)).filter(|adapter| adapter.has_session(&runtime.id));
        let Some(adapter) = adapter else {
            return self.append_activity(runtime, failed(NO_BOUND_SESSION.to_owned())).await;
        };
        // Attachments are folded into the answer by the host, so the adapter interface stays free of a second attachment channel: as the
        // `Attached file: <name> (<absolute path>)` lines a message-mode echo prints, after the answer. `decide` refused any file that did not resolve;
        // "(not available)" covers one that vanished since, rather than a bare name the agent cannot tell from prose.
        let mut folded = answers;
        for (question_id, attachments) in attachments_by_question_id.unwrap_or_default() {
            if attachments.is_empty() {
                continue;
            }
            let mut lines = Vec::new();
            for attachment in &attachments {
                let path = self.store.resolve_attachment(&runtime.id, attachment.id()).await.ok();
                lines.push(attached_file_line(attachment.name(), path.as_deref()));
            }
            // A multi-select answer stays an array, its lines one more entry after the selections: every adapter matches each selection to its option
            // (Grok reads anything unmatched as a free-text note), so joining them into one string would lose them as selections. A single answer is
            // text.
            let block = lines.join("\n");
            let with_files = match folded.get(&question_id) {
                Some(Value::Array(selected)) => {
                    Value::Array(selected.iter().filter(|item| item.is_string()).cloned().chain([Value::String(block)]).collect())
                }
                Some(Value::String(answer)) if !answer.is_empty() => Value::String(format!("{answer}\n\n{block}")),
                _ => Value::String(block),
            };
            folded.insert(question_id, with_files);
        }
        let answering = adapter.respond_to_user_input(&runtime.id, &request_id, folded, UserInputResponseOptions::default());
        match answering.await {
            Ok(()) => Ok(()),
            Err(error) => self.append_activity(runtime, failed(describe_failure(&error))).await,
        }
    }

    /// The refs, each stamped with the size on disk; refuses the first one that is gone or over its own byte limit.
    pub(crate) async fn resolve_turn_attachments(self: &Rc<Self>, thread_id: &str, refs: &[AttachmentRef]) -> Result<Vec<AttachmentRef>> {
        // "the bounds are checked against the file the host stat'd, not against what the client claimed". The upload hop checks the stat against the
        // *declared* mime and the command hop checks the *declared* size, so neither alone closes the gap: this is the one place both are known. The
        // STAT'd size stamped here is what the adapter judges native ingestion on (OpenCode's 20 MiB file-part cap).
        let mut resolved = Vec::with_capacity(refs.len());
        for attachment in refs {
            let name = attachment.name();
            let missing = || invalid_command(format!("Attachment '{name}' is not available."));
            let path = self.store.resolve_attachment(thread_id, attachment.id()).await.map_err(|_| missing())?;
            let size = rt::fs::stat(&path).await.map_err(|_| missing())?.size as i64;
            let limit = if matches!(attachment, AttachmentRef::Image(_)) { MAX_TURN_IMAGE_BYTES } else { MAX_TURN_FILE_BYTES };
            if size > limit {
                return Err(invalid_command(format!("Attachment '{name}' is {size} bytes, over the {limit}-byte limit.")).into());
            }
            let mut stamped = attachment.clone();
            match &mut stamped {
                AttachmentRef::Image(image) => image.size_bytes = size,
                AttachmentRef::File(file) => file.size_bytes = size,
                AttachmentRef::Unknown(other) => other.size_bytes = Some(size),
            }
            resolved.push(stamped);
        }
        Ok(resolved)
    }

    /// The highest checkpoint's turn count; 0 without one.
    pub(crate) fn max_checkpoint_turn_count(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> i64 {
        // NOT the thread's turn count: turns count by ORDER (`started_turns`), and the checkpoint list is sparse wherever git was absent, a capture
        // failed or history was resumed. Only the diff route's range check and the placeholder's no-ordinal fallback still read it.
        runtime.state.borrow().checkpoints.iter().map(|checkpoint| checkpoint.checkpoint_turn_count).fold(0, i64::max)
    }

    /// Take the provider's conversation back to the target: a rollback in the live session, or a rewound start.
    pub(crate) async fn rewind_provider(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead, target: RollbackTarget) -> Result<()> {
        let adapter = self.adapter_for(head.adapter)?;
        // A stopped tab or a new host has the conversation on disk only. Load it in its own account. A file-backed adapter can open directly on the cut,
        // saving a provider launch and shutdown.
        if !adapter.has_session(&runtime.id) && self.persisted_resume_cursor(runtime, head).is_some() {
            self.ensure_session(runtime, EnsureSessionOptions { pending_turn_start: false, rewind: Some(target.clone()) }).await?;
            if adapter.methods().start_rewound_session {
                return Ok(());
            }
        }
        let bound = runtime.bound.borrow().clone();
        let rolling = adapter.rollback_thread(&runtime.id, target.dropped_turn_ids.len() as i64, target);
        // A native fork moves the conversation even if no further turn is sent. Claude also closes the old process, which clears `runtime.bound`.
        let Some(replacement) = rolling.await? else { return Ok(()) };
        if let Some(bound) = bound
            && adapter.has_session(&runtime.id)
        {
            *runtime.bound.borrow_mut() = Some(BoundSessionShape { session: replacement.clone(), ..bound });
        }
        if let Some(resume_cursor) = replacement.resume_cursor {
            self.upsert_binding(runtime, ProviderSessionBindingPatch { resume_cursor: Some(resume_cursor.clone()), ..Default::default() }).await;
            let mut session = self.current_session(runtime);
            session.set_resume_cursor(resume_cursor);
            self.persist_session(runtime, session, PersistSessionOptions { fresh_cursor: true, ..Default::default() }).await?;
        }
        Ok(())
    }

    /// [`Self::revert_effect`]'s steps, cut by turn ORDER. `target_turn_count` is the number of started turns kept; the rest are named to the
    /// adapter by id ([`RollbackTarget`]), and their checkpoints are pruned by their own counts as well as by `> target`: a thread checkpointed before
    /// the counts followed the turns can hold a dropped turn's ref far below the target.
    async fn revert_to(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead, target_turn_count: i64) -> Result<()> {
        // Before anything on disk, in the ref store or in the provider is touched.
        self.checkpoints.assert_rollback_supported(head.adapter)?;
        let turns = runtime.state.borrow().turns.clone();
        let mut retained_turn_ids: Vec<String> = started_turns(&turns).iter().map(|turn| turn.turn_id.to_owned()).collect();
        let kept = usize::try_from(target_turn_count).unwrap_or(0).min(retained_turn_ids.len());
        let dropped_turn_ids = retained_turn_ids.split_off(kept);
        let dropped_ids: IndexSet<String> = dropped_turn_ids.iter().cloned().collect();
        if let Some(first) = dropped_turn_ids.first().cloned() {
            let target = RollbackTarget { first_removed_turn_id: first, dropped_turn_ids, retained_turn_ids };
            self.rewind_provider(runtime, head, target).await?;
        }
        self.rearm_rewound_fork_handoff(runtime, head, &dropped_ids).await?;
        let dropped_turn_counts: IndexSet<i64> = runtime
            .state
            .borrow()
            .checkpoints
            .iter()
            .filter(|checkpoint| checkpoint.turn_id.as_ref().is_some_and(|turn_id| dropped_ids.contains(turn_id)))
            .map(|checkpoint| checkpoint.checkpoint_turn_count)
            .collect();
        let pruning = self.checkpoints.prune_above(PruneAboveInput {
            thread_id: runtime.id.clone(),
            cwd: head.cwd.clone(),
            target_turn_count,
            dropped_turn_counts: Some(dropped_turn_counts.into_iter().collect()),
        });
        // The provider no longer has the dropped turns, so neither may the timeline; the service deletes the refs before its next capture.
        let prune_failure = pruning.await.err().map(|error| describe_failure(&error));
        let reverted = ThreadRevertedPayload { turn_count: target_turn_count, origin: rt::Origin::new() };
        self.append(runtime, vec![self.build_event.build(&runtime.id, reverted, EventBuilderOptions::default())]).await?;
        runtime.reverted_to.set(Some(target_turn_count));
        if let Some(detail) = prune_failure {
            let warning = ActivityInput {
                kind: "runtime.warning".to_owned(),
                tone: Some(ThreadActivityTone::Info),
                summary: "The rewound turns' checkpoints could not be deleted yet; it is tried again before the next checkpoint".to_owned(),
                detail: Some(detail),
                ..Default::default()
            };
            if let Err(error) = self.append_activity(runtime, warning).await {
                self.logger.warn(&format!("agent-host: could not note the checkpoints {}'s rewind left", runtime.id), Some((&error).into()));
            }
        }
        let _ = self.store.prune_attachments(PruneAttachmentsInput { thread_id: Some(runtime.id.clone()), ..Default::default() }).await;
        Ok(())
    }

    /// `/revert`: the provider, then the checkpoint refs, then `thread.reverted`; any failure is one row.
    pub(crate) async fn revert_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, target_turn_count: i64) -> Result<()> {
        let Some(head) = self.head_of(runtime) else { return Ok(()) };
        let Err(error) = self.revert_to(runtime, &head, target_turn_count).await else { return Ok(()) };
        // Any failure is appended as an activity with tone `error`, not raised as a modal.
        let mut payload = Map::new();
        payload.insert("turnCount".to_owned(), target_turn_count.into());
        let failed = ActivityInput {
            kind: "checkpoint.revert.failed".to_owned(),
            summary: "Rewind failed".to_owned(),
            detail: Some(describe_failure(&error)),
            payload: Some(payload),
            ..Default::default()
        };
        self.append_activity(runtime, failed).await
    }
}

/// A message-mode answer as the user turn the agent receives: **every question is echoed before its answer**, joined by blank lines, and each question's
/// attachments follow as `Attached file: <name> (<path>)` lines naming the absolute host path (`path_by_id`). The provider parked no request, so the
/// text is all that tells the agent which question was answered. A multi-select answer is joined with commas.
pub(crate) fn answer_message_text(
    questions: &[UserInputQuestion],
    answers: &Map<String, Value>,
    attachments_by_question_id: Option<&AttachmentsByQuestionId>,
    path_by_id: &IndexMap<String, String>,
) -> String {
    let mut parts = Vec::new();
    for entry in questions {
        let value = match answers.get(&entry.id) {
            Some(Value::Array(selected)) => selected.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
            Some(Value::String(text)) => text.clone(),
            _ => String::new(),
        };
        let value = trim(&value);
        let attachments = attachments_by_question_id.and_then(|by_id| by_id.get(&entry.id)).map_or(&[][..], Vec::as_slice);
        if value.is_empty() && attachments.is_empty() {
            continue;
        }
        let mut lines = vec![trim_end(&format!("{}\n{value}", entry.question)).to_owned()];
        for attachment in attachments {
            lines.push(attached_file_line(attachment.name(), path_by_id.get(attachment.id()).map(String::as_str)));
        }
        parts.push(lines.join("\n"));
    }
    parts.join("\n\n")
}

/// The row of an interrupt that did not go through.
fn interrupt_failed(detail: String, turn_id: Option<&str>) -> ActivityInput {
    ActivityInput {
        kind: "provider.turn.interrupt.failed".to_owned(),
        summary: "Provider turn interrupt failed".to_owned(),
        detail: Some(detail),
        turn_id: turn_id.map(str::to_owned),
        ..Default::default()
    }
}
