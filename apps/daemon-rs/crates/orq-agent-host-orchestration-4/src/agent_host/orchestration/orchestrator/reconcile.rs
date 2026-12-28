//! The boot reconcile: an orphan settled or continued, stale turns and leftover work closed (orchestrator.ts 7853–8182, 8462–8784, 9723–9833).
use super::state::*;
use super::*;
use super::commit::{ActivityInput, PersistSessionOptions};
use super::continuation::{asks, binding_status};
use indexmap::IndexSet;
use orq_agent_host_1::agent_host::services::LoadHeadOptions;
use orq_agent_host_boxes_1::agent_host::adapter::SendTurnInput;
use orq_agent_host_orchestration_1::agent_host::orchestration::continuation_prompt::{ContinuationCause, ContinuationPromptInput, continuation_prompt};
use orq_agent_host_orchestration_1::agent_host::orchestration::pending_wake::wake_consumed;
use orq_agent_host_orchestration_2::agent_host::orchestration::events::EventBuilderOptions;
use orq_agent_host_orchestration_3::agent_host::orchestration::continuation_policy::{
    ContinuationDetails, RevivalMarkInput, active_top_level_work, auto_continue_chain, continuation_retry_delay, loop_cap_reached, merge_stopped_work,
    promptless_allowed, request_pending, revival_mark_for, stopped_work_fields, with_auto_continue,
};
use orq_agent_host_store_1::agent_host::orchestration::leftover_work::{
    LeftoverWorkInput, background_work_stopped_notice, left_running_after_host_stop_note, legacy_launch_starts, leftover_work_closings,
};
use orq_agent_host_support_1::agent_host::host_protocol::{
    AUTO_CONTINUE_LOOP_MESSAGE, CONTINUATION_FAILED_MESSAGE, CONTINUATION_SEND_FAILED_MESSAGE, CRASH_RESUME_LIMIT_MESSAGE, CRASH_RESUME_SUMMARY,
    crash_resume_detail, crash_revival_detail,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AutoContinue, ContinueAfterRestart, CrashResumedTurn, DomainEventMetadata, InteractionMode, ProviderSessionStatus, ThreadActivityAppendedPayload,
    ThreadActivityTone, ThreadSessionState, ThreadSessionStatus, Turn, TurnState,
};
use rt::date;
use serde_json::{Map, json};

/// What every try of one continuation sends ([`Core::send_continuation`]).
struct Continuation {
    adapter_id: AgentAdapterId,
    prompt: String,
    promptless_ok: bool,
    crash_attempt: Option<i64>,
    /// The automatic continues before it.
    chain: Vec<AutoContinue>,
}

impl Core {
    /// When the thread's log was last written (ISO).
    pub(crate) fn last_write_at(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> String {
        let stamp = runtime.state.borrow().head.as_ref().map(|head| head.updated_at.clone());
        stamp.filter(|stamp| date::parse(stamp).is_finite()).unwrap_or_else(|| self.clock.now_iso())
    }

    /// When a crashed host's turn is settled at: its last sign of life, never now. [`Self::last_write_at`], or the start of a turn it settles when that is
    /// later (for a turn that never started, its request): ingestion stamps a flushed message with its first delta's time, so the last line can read seconds
    /// before the start of the very turn it belongs to, and a settle stamped there ended the turn before it began.
    pub(crate) fn crash_settle_at(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> String {
        let mut settle_at = self.last_write_at(runtime);
        let mut settle_ms = date::parse(&settle_at);
        // The turns the settle ends: every one still unsettled.
        for turn in runtime.state.borrow().turns.iter().filter(|turn| !turn.state.is_settled()) {
            for began in [turn.started_at.as_deref(), Some(turn.requested_at.as_str())].into_iter().flatten() {
                let began_ms = date::parse(began);
                if began_ms.is_finite() && began_ms > settle_ms {
                    settle_at = began.to_owned();
                    settle_ms = began_ms;
                }
            }
        }
        settle_at
    }

    /// Settle the thread's turn as failed: an error row and an `error` session. `settled_at`: `None` is now.
    pub(crate) async fn settle_as_error(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, message: &str, settled_at: Option<&str>) -> Result<()> {
        runtime.crash_resumed_turn.replace(None);
        self.write_marker(runtime, None).await;
        // The binding follows the session (`status`), never the cursor: a thread that could not be continued is still resumable by hand from the same cursor,
        // so clearing it here would throw away the conversation the user is about to send into (*T3: `serverRuntimeStartup.ts:588-604`*).
        self.upsert_binding(runtime, binding_status(ProviderSessionStatus::Stopped)).await;
        let session = self.current_session(runtime).failed(message.to_owned());
        self.persist_session(runtime, session, PersistSessionOptions { occurred_at: settled_at.map(str::to_owned), ..Default::default() }).await?;
        let row = ActivityInput {
            kind: "runtime.error".to_owned(),
            summary: "Session did not survive a restart".to_owned(),
            detail: Some(message.to_owned()),
            ..Default::default()
        };
        self.append_activity(runtime, row).await
    }

    /// Settle a turn start queued longer ago than [`PENDING_TURN_GRACE_MS`]: its send never happened.
    pub(crate) async fn settle_stale_pending_turns(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        if self.head_of(runtime).is_none() {
            return Ok(());
        }
        let now = self.now_ms() as f64;
        let stale = runtime.state.borrow().turns.iter().any(|turn| {
            if turn.state != TurnState::Pending {
                return false;
            }
            let requested_at = date::parse(&turn.requested_at);
            !requested_at.is_finite() || now - requested_at > PENDING_TURN_GRACE_MS as f64
        });
        if !stale {
            return Ok(());
        }
        // The notice rides the turn the head says is running: read before the settle clears it.
        let running_turn_id = self.current_session(runtime).active_turn_id;
        // Settling is by session status: `stopped` folds the pending turn to `interrupted` without claiming the session itself failed. Written even
        // when the session already reads `stopped`: it is what ends the turn, and a settle skipped as an unchanged session left the turn `pending` for good.
        let session = ThreadSessionState { status: ThreadSessionStatus::Stopped, active_turn_id: None, ..self.current_session(runtime) };
        let options = PersistSessionOptions { occurred_at: Some(self.crash_settle_at(runtime)), force: true, ..Default::default() };
        self.persist_session(runtime, session, options).await?;
        let row = ActivityInput {
            kind: "provider.turn.start.failed".to_owned(),
            summary: "Queued message was not sent".to_owned(),
            detail: Some(CONTINUATION_FAILED_MESSAGE.to_owned()),
            turn_id: running_turn_id,
            ..Default::default()
        };
        self.append_activity(runtime, row).await
    }

    /// Some adapter has a session for the thread.
    pub(crate) fn has_live_session(self: &Rc<Self>, thread_id: &str) -> bool {
        self.all_adapters().iter().any(|(_, adapter)| adapter.list_sessions().iter().any(|session| session.thread_id == thread_id))
    }

    /// Closes the calls, tasks and requests the log still shows running that no process can end any more (`leftover_work_closings`), before anyone can read
    /// the thread. Never for a thread an adapter lists as live: what a live session runs is its own. `running_turn_id` as
    /// `LeftoverWorkInput::running_turn_id`.
    async fn close_leftover_work(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, running_turn_id: Option<Option<&str>>) -> Result<()> {
        if self.head_of(runtime).is_none() || runtime.deleted.get() || self.has_live_session(&runtime.id) {
            return Ok(());
        }
        let shells_outlive = self.stop_survival_of(runtime).is_some_and(|capabilities| capabilities.background_shells_outlive_session == Some(true));
        let next_id = || self.ids.event_id();
        let mut closed = IndexSet::new();
        let mut appended = Vec::new();
        // In passes, because the roster lists at most `ROSTER_LIMIT` rows, live ones first: past that many running tasks the rest come into view only once the
        // first are closed. A pass skips every unit an earlier one closed, so the loop ends.
        loop {
            let occurred_at = self.clock.now_iso();
            let closings = leftover_work_closings(
                &runtime.state.borrow(),
                LeftoverWorkInput {
                    background_left_running_note: shells_outlive.then(|| left_running_after_host_stop_note(None)),
                    closed: Some(&closed),
                    running_turn_id,
                    ..LeftoverWorkInput::new(&occurred_at, &next_id)
                },
            );
            if closings.is_empty() {
                break;
            }
            closed.extend(closings.iter().map(|closing| closing.key.clone()));
            let events = closings.iter().map(|closing| {
                let options = EventBuilderOptions {
                    occurred_at: Some(occurred_at.clone()),
                    metadata: DomainEventMetadata { request_id: closing.request_id.clone(), ..Default::default() },
                    ..Default::default()
                };
                self.build_event.build(&runtime.id, ThreadActivityAppendedPayload { activity: Rc::new(closing.activity.clone()), origin: rt::Origin::new() }, options)
            });
            let events = events.collect();
            self.append(runtime, events).await?;
            appended.extend(closings);
        }
        // Background work that died with the process is said where the user reads, not only in the roster rows the closings just ended.
        if let Some(notice) = background_work_stopped_notice(&appended) {
            let row = ActivityInput {
                kind: "runtime.warning".to_owned(),
                tone: Some(ThreadActivityTone::Info),
                summary: notice.summary,
                detail: Some(notice.detail),
                turn_id: running_turn_id.flatten().map(str::to_owned),
                ..Default::default()
            };
            self.append_activity(runtime, row).await?;
        }
        Ok(())
    }

    /// The start that names a launch id for every settled agent an older host launched with none (`legacy_launch_starts`), so the roster can reopen it. The
    /// paths and guards of the closings.
    async fn record_legacy_launches(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        if self.head_of(runtime).is_none() || runtime.deleted.get() || self.has_live_session(&runtime.id) {
            return Ok(());
        }
        let launches = legacy_launch_starts(&runtime.state.borrow(), &|| self.ids.event_id());
        if launches.is_empty() {
            return Ok(());
        }
        let occurred_at = self.clock.now_iso();
        let events = launches.into_iter().map(|activity| {
            let options = EventBuilderOptions { occurred_at: Some(occurred_at.clone()), ..Default::default() };
            self.build_event.build(&runtime.id, ThreadActivityAppendedPayload { activity: Rc::new(activity), origin: rt::Origin::new() }, options)
        });
        let events = events.collect();
        self.append(runtime, events).await.map(drop)
    }

    /// What a thread's first load in a host lifetime owes the rows its last process wrote: the work it left open, closed
    /// ([`Self::close_leftover_work`]), then the launch ids an older host never wrote ([`Self::record_legacy_launches`]), after the closings, so an agent they
    /// just stopped reads as the settled agent it is. Best-effort: a failure is logged.
    pub(crate) async fn repair_leftovers(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, running_turn_id: Option<Option<&str>>) {
        if let Err(error) = self.close_leftover_work(runtime, running_turn_id).await {
            self.logger.warn(&format!("agent-host: failed to close what {}'s last process left running", runtime.id), Some((&error).into()));
        }
        if let Err(error) = self.record_legacy_launches(runtime).await {
            self.logger.warn(&format!("agent-host: failed to name the launches of {}'s legacy agents", runtime.id), Some((&error).into()));
        }
        // Host updates: the work the mark said ran is closed now (or a live session of this host owns it): the mark has done its job.
        if let Some(mark_write) = self.sync_background_work_mark(runtime) {
            mark_write.await;
        }
    }

    /// The boot-time settle a thread the reconcile did not fold was spared, on its first load. A failure is logged.
    pub(crate) async fn settle_on_first_load(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        if let Err(error) = self.settle_stale_pending_turns(runtime).await {
            self.logger.warn(&format!("agent-host: failed to settle {} on its first load", runtime.id), Some((&error).into()));
        }
        self.repair_leftovers(runtime, None).await;
    }

    pub(crate) fn reconcile(self: &Rc<Self>) -> Promise<()> {
        let core = self.clone();
        rt::spawn(async move {
            // The head is the startup index: `reconcile_thread` inspects the small atomic head first and cold-folds only a thread that can actually be
            // orphaned. Never blocks or fails startup on one bad thread: every candidate is handled and settled individually, and a failure of the whole
            // pass is logged.
            let live = core.live_session_thread_ids();
            match core.store.list_threads().await {
                Ok(thread_ids) => {
                    for thread_id in thread_ids {
                        // Host updates: another host's thread waits for its adoption (`adopt_thread`).
                        if core.ownership.is_foreign(&thread_id) {
                            continue;
                        }
                        if let Err(error) = core.reconcile_thread(&thread_id, &live).await {
                            core.logger.warn(&format!("agent-host: reconcile failed for {thread_id}"), Some((&error).into()));
                        }
                    }
                }
                Err(error) => core.logger.warn("agent-host: thread reconciliation failed", Some((&error).into())),
            }
            // A no-op before the gate; `open_gate` starts them then.
            core.start_goal_resumes();
        })
    }

    /// One thread of [`Self::reconcile`], and an adopted one. `live`: the threads a provider session of this host serves, which it leaves alone.
    pub(crate) async fn reconcile_thread(self: &Rc<Self>, thread_id: &str, live: &IndexSet<String>) -> Result<()> {
        // Anything the host can see running is excluded first, so an adopted host is not reconciled against itself.
        if live.contains(thread_id) {
            return Ok(());
        }
        // orphaned-or-not is decided from `meta.json` alone (`commit` rewrites it on every session transition for exactly this
        // reader) and only an orphan is folded here. An idle thread is left on disk; the settle it is owed runs on its first load. A thread already in memory
        // keeps the full path (it costs nothing), and a head that cannot be read decides nothing: that thread is folded, as every thread was. Metadata only
        // (`seed_runtime: false`): deciding that a thread needs nothing must not read its `events.ndjson` either.
        let known = self.runtimes.borrow().contains_key(thread_id) || self.loading_runtimes.borrow().contains_key(thread_id);
        if !known {
            let persisted = self.store.load_head(thread_id, LoadHeadOptions { seed_runtime: Some(false) }).await.unwrap_or(None);
            // Host updates: work a dead process ran may be the agent's to revive.
            let idle = |head: &ThreadHead| !is_orphaned_head(head, None) && head.pending_wake.is_none() && !head.background_work_live;
            if let Some(head) = persisted.filter(idle) {
                self.boot_settle_pending.borrow_mut().insert(thread_id.to_owned());
                // Decided off the same `meta.json` read: the handover marked this thread's continuing goal for a resume after the gate, or a
                // deploy held it (a crash while holding leaves the same).
                if head.resume_goal_after_restart || head.goal_held_for_handover {
                    self.goal_resume_pending.borrow_mut().insert(thread_id.to_owned());
                }
                return Ok(());
            }
        }
        let runtime = &self.load_runtime(thread_id).await?;
        // A thread directory that fails to parse marks that thread `error`; it never affects other threads or host startup.
        let Some(head) = self.head_of(runtime) else { return Ok(()) };
        // The goal hold on the full path too: an orphan the handover also marked (a manual stop mid-turn, a crash during a held goal's final turn), or a
        // thread already in memory.
        if head.resume_goal_after_restart || head.goal_held_for_handover {
            self.goal_resume_pending.borrow_mut().insert(thread_id.to_owned());
        }
        let session = &head.session;
        // A pending wake the previous host left (`pending_wake`): a turn that started after it, or the user's own message, consumed it, and it goes; otherwise
        // the agent is handed what finished, and nothing below applies: no turn was running.
        let wake = runtime.pending_wake.borrow().clone();
        if let Some(wake) = wake {
            if session.active_turn_id.is_some() || wake_consumed(&wake, &runtime.state.borrow().turns) {
                self.clear_pending_wake(runtime).await;
            } else {
                return self.deliver_pending_wake(runtime, head, wake).await;
            }
        }
        let marker = head.continue_after_restart.as_ref();
        // Host updates (`continuation_policy`): a crash that killed subagents, or fresh background commands, in a thread with no turn running revives it as
        // a `/stop`'s revival marker would, decided off the roster the dead process left.
        let survival = self.stop_survival_of(runtime);
        let still_active = || active_top_level_work(&runtime.state.borrow().roster, survival.as_deref());
        let crash_revival = if marker.is_none() && !is_live_orphan(&head) && head.background_work_live {
            let stopped = still_active();
            revival_mark_for(RevivalMarkInput { turns: &runtime.state.borrow().turns, stopped: &stopped, stop_at_ms: self.now_ms() })
        } else {
            None
        };
        let orphaned = is_orphaned_head(&head, Some(&runtime.state.borrow().turns)) || crash_revival.is_some();
        // The intentional stop's handover: a marked turn the host's teardown settled, continued, never settled again (`continues_settled_turn`).
        let settled_by_teardown = orphaned && !is_live_orphan(&head);
        if !orphaned {
            // A marker that names nothing to continue (its turn ended on its own, or is no longer the latest) is stale: it goes, so it can never continue an
            // old turn later (`marker_matches` below).
            if marker.is_some() {
                self.write_marker(runtime, None).await;
            }
            // Threads without an active turn are not resumed eagerly; the first `send_turn` re-adopts them (lazy recovery). One folded here all the same
            // (its head could not be read, or it was already in memory) is owed what `settle_on_first_load` does: no live session serves it (`live`, above),
            // so nothing can own what its log still shows running.
            self.settle_stale_pending_turns(runtime).await?;
            self.repair_leftovers(runtime, None).await;
            return Ok(());
        }

        // Decided before anything is written (every input is a read) because an orphan that is not continued is settled before anything else.
        let closed = runtime.deleted.get() || asks(self.options.is_thread_closed.as_ref(), thread_id).await?;
        // With no active turn a marker matches only when it was prepared (a host died between preparing and sending) or names the turn the teardown settled: an
        // unprepared marker that names neither is a stale one, and a crash while a NEW
        // turn's session was starting must not continue the old turn in its place.
        let marker_matches = marker.is_some_and(|marker| match &session.active_turn_id {
            None => marker.prepared == Some(true) || settled_by_teardown,
            Some(active_turn_id) => marker.turn_id == *active_turn_id,
        });
        let opt_in = asks(self.options.continuation_enabled.as_ref(), &head.project_path).await?;
        let has_cursor = self.persisted_resume_cursor(runtime, &head).is_some();
        // The turn a continuation continues: the running one, else the marker's (or, for a crash's revival, the thread's latest).
        let turn_id = session
            .active_turn_id
            .clone()
            .or_else(|| marker.map(|marker| marker.turn_id.clone()))
            .or_else(|| crash_revival.as_ref().map(|mark| mark.turn_id.clone()));
        // Crash-safe resume. A clean stop hands its running turns over: `/stop` marks them first (an unprepared marker naming the turn), and the teardown settles
        // them. An orphan with no such marker (its head still reads running, or a resume was prepared and never finished) is what a host that stopped
        // UNEXPECTEDLY leaves (a crash, an OOM kill, its tmux session killed): `meta.json` is rewritten on every session transition, so the head is the in-flight
        // record. Such a resume is counted (the marker's `crash_attempt` while it is prepared, `crash_resumed_turn` while the resumed turn runs) so work that
        // keeps taking the host down is resumed at most MAX_CRASH_RESUME_ATTEMPTS times in a row, never in a loop; and it says so in the chat.
        let handed_over = marker.is_some_and(|marker| marker.prepared != Some(true)) && marker_matches;
        let crash_attempt = (!handed_over).then(|| prior_crash_attempts(&head, Some(&runtime.state.borrow().turns)) + 1);
        // A newer turn (the user's message after the one that was running) wins: the older turn is never continued in its place.
        let superseded = turn_id.as_deref().is_some_and(|turn_id| has_later_turn(Some(&runtime.state.borrow().turns), turn_id));
        let eligible = !closed
            && has_cursor
            && !superseded
            && (marker_matches
                || (opt_in && session.status == ThreadSessionStatus::Running && session.active_turn_id.is_some())
                || (opt_in && crash_revival.is_some()));
        let exhausted = eligible && crash_attempt.is_some_and(|attempt| attempt > MAX_CRASH_RESUME_ATTEMPTS);
        // Host updates: a thread the hosts keep continuing (restart after restart, nobody writing in between) is not continued again.
        let chain = auto_continue_chain(head.auto_continues.as_deref().unwrap_or_default(), &runtime.state.borrow().turns, self.now_ms());
        let looping = eligible && !exhausted && loop_cap_reached(&chain);
        let continuable = eligible && !exhausted && !looping;
        // What the restart stopped, read before any repair below closes it: the marker's record of a `/stop`, and what the roster still shows running (a crash,
        // or a teardown whose rows never reached the log).
        let marked_work = marker.and_then(|marker| marker.stopped_work.as_deref()).unwrap_or_default();
        let stopped = merge_stopped_work(marked_work, &still_active());
        let more_stopped_work = marker.and_then(|marker| marker.more_stopped_work);
        let revival = marker.is_some_and(|marker| marker.revival) || crash_revival.is_some();
        let request_cancelled = marker.is_some_and(|marker| marker.request_cancelled) || request_pending(&runtime.state.borrow().pending);

        // The bounded grace window. A `/turn` commits its message and its pending turn row BEFORE the effect runs, so a host that dies in that window leaves
        // a `pending` turn with an idle head: not "orphaned" by the filter above, but the latest-turn summary reports it forever and the status line shows the
        // thread working with nothing behind it. Its settle is the reconcile's first row when it writes one, and ends this orphan's running turn with the
        // pending one.
        self.settle_stale_pending_turns(runtime).await?;

        let turn_id = match turn_id {
            Some(turn_id) if continuable => turn_id,
            _ => {
                if settled_by_teardown && !looping && !exhausted {
                    // The teardown's rows already said what happened (the turn interrupted, the session stopped) and the thread cannot be continued (its tab
                    // closed, its cursor gone): the marker goes, nothing else is written.
                    self.write_marker(runtime, None).await;
                    self.repair_leftovers(runtime, None).await;
                    return Ok(());
                }
                // Archived and deleted threads, threads whose project opted out, and threads with no cursor are settled, never continued, at the time the
                // dead process last wrote (`crash_settle_at`), not at this restart: the host notices only now, so what it then writes (the error, and the closing
                // of the work the process left open) carries the clock's time. The settle comes first, so the log's times never go back. A turn whose automatic
                // resumes after unexpected stops ran out says so instead. So does one the loop cap stopped, even when the teardown had settled its turn
                // already: the user is told why nothing goes on.
                if exhausted {
                    let stops = crash_attempt.unwrap_or(0) - 1;
                    self.logger.warn(
                        &format!("agent-host: not resuming {thread_id} again: the agent host stopped unexpectedly {stops} time(s) in a row while it ran"),
                        None,
                    );
                }
                if looping {
                    let continues = chain.len();
                    self.logger.warn(
                        &format!("agent-host: not continuing {thread_id} again: it was continued {continues} times in a row after restarts"),
                        None,
                    );
                    runtime.auto_continues.replace(None);
                }
                let message = if exhausted {
                    CRASH_RESUME_LIMIT_MESSAGE
                } else if looping {
                    AUTO_CONTINUE_LOOP_MESSAGE
                } else {
                    CONTINUATION_FAILED_MESSAGE
                };
                self.settle_as_error(runtime, message, Some(&self.crash_settle_at(runtime))).await?;
                // A parked request's cancellation rides the turn the head said was running, as a Stop's does, though the settle has just cleared it.
                self.repair_leftovers(runtime, Some(session.active_turn_id.as_deref())).await;
                return Ok(());
            }
        };

        // What the dead process still had running is closed before its turn is continued, and its legacy agents' launches named: a continuation's process owns
        // none of it, and may relaunch any of them.
        self.repair_leftovers(runtime, Some(session.active_turn_id.as_deref())).await;

        // 1/2. The marker is written AGAIN, with `prepared`, immediately before the continuation is sent: that is what makes recovery survive a host that dies
        // between resuming and sending. Durable first, dispatched second: the marker and the binding's `starting` both reach disk BEFORE any send, so a host
        // that dies between resuming and sending is recovered by the next boot rather than looking like a settled thread
        // (*T3: `serverRuntimeStartup.ts:655-690`*).
        let prepared = async {
            // An unexpected stop's resume carries its attempt, so a host that dies before the send below counts on from it, and what was stopped, which the
            // repair above has just closed, so its prompt still names it.
            let named = stopped_work_fields(&stopped, more_stopped_work.unwrap_or(0));
            let marker = ContinueAfterRestart {
                turn_id: turn_id.clone(),
                prepared: Some(true),
                marked_at: Some(self.clock.now_iso()),
                crash_attempt,
                revival,
                stopped_work: named.stopped_work,
                more_stopped_work: named.more_stopped_work,
                request_cancelled,
                origin: rt::Origin::new(),
            };
            self.write_marker(runtime, Some(marker)).await;
            self.upsert_binding(runtime, binding_status(ProviderSessionStatus::Starting)).await;
            let session = ThreadSessionState { status: ThreadSessionStatus::Starting, active_turn_id: None, ..session.clone() };
            self.persist_session(runtime, session, PersistSessionOptions::default()).await
        };
        if let Err(error) = prepared.await {
            // A prepare that cannot reach disk must not be followed by a send: the turn would then be running with nothing durable saying so
            // (*T3: `serverRuntimeStartup.ts:684-693`*).
            self.logger.warn(&format!("agent-host: failed to prepare the continuation of {thread_id}"), Some((&error).into()));
            return self.settle_as_error(runtime, CONTINUATION_FAILED_MESSAGE, None).await;
        }

        if let Some(attempt) = crash_attempt {
            // The user is told: a turn picked up after a crash is not one they expect, unlike a deploy's handover. Best-effort: a lost note never stops the
            // resume.
            self.logger.info(
                &format!("agent-host: resuming {thread_id} after an unexpected stop (attempt {attempt} of {MAX_CRASH_RESUME_ATTEMPTS})"),
                None,
            );
            let detail = if revival { crash_revival_detail } else { crash_resume_detail };
            let mut payload = Map::new();
            payload.insert("crashResume".to_owned(), json!({ "attempt": attempt, "maxAttempts": MAX_CRASH_RESUME_ATTEMPTS }));
            let row = ActivityInput {
                kind: "runtime.warning".to_owned(),
                tone: Some(ThreadActivityTone::Info),
                summary: CRASH_RESUME_SUMMARY.to_owned(),
                detail: Some(detail(attempt, MAX_CRASH_RESUME_ATTEMPTS)),
                turn_id: Some(turn_id.clone()),
                payload: Some(payload),
                ..Default::default()
            };
            if let Err(error) = self.append_activity(runtime, row).await {
                self.logger.warn(&format!("agent-host: could not note the crash resume of {thread_id}"), Some((&error).into()));
            }
        }

        // What was cut and what was stopped, named, so the agent relaunches what it still needs (`continuation_prompt`).
        let prompt = continuation_prompt(ContinuationPromptInput {
            cause: if crash_attempt.is_some() { ContinuationCause::Crash } else { ContinuationCause::Restart },
            revival,
            stopped: &stopped,
            more_stopped: more_stopped_work.unwrap_or(0),
            request_cancelled,
        });
        let promptless_ok = promptless_allowed(&ContinuationDetails { revival, stopped_work: None, more_stopped_work, request_cancelled }, &stopped);

        // 3. Forked: the loop only prepares the continuation. A start that fails for a transient reason is tried again later.
        let continuation = Rc::new(Continuation { adapter_id: head.adapter, prompt, promptless_ok, crash_attempt, chain });
        self.run_effect(runtime, self.continuation_effect(runtime, continuation, 0)).detach();
        Ok(())
    }

    /// One try of a prepared continuation. A start that fails for a transient reason is tried again later; any other failure settles the thread.
    fn continuation_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, continuation: Rc<Continuation>, retries_done: usize) -> EffectTask {
        let (core, runtime) = (self.clone(), runtime.clone());
        effect(move || async move {
            let Err(error) = core.send_continuation(&runtime, &continuation).await else { return Ok(()) };
            let thread_id = &runtime.id;
            // The stop itself most likely tore the start down: the prepared marker is the next host's.
            let prepared = runtime.continue_after_restart.borrow().as_ref().is_some_and(|marker| marker.prepared == Some(true));
            if core.host_stopping() && prepared {
                core.logger.info(&format!("agent-host: stopping while continuing {thread_id}; the next host continues it"), None);
                return Ok(());
            }
            let retry_in_ms = if core.host_stopping() { None } else { continuation_retry_delay(&error, retries_done) };
            if let Some(retry_in_ms) = retry_in_ms {
                core.logger.warn(
                    &format!("agent-host: could not continue {thread_id} after a restart yet; trying again in {retry_in_ms} ms"),
                    Some((&error).into()),
                );
                let retry = core.continuation_effect(&runtime, continuation.clone(), retries_done + 1);
                core.retry_continuation_later(&runtime, &error, retry_in_ms, retry).await;
                return Ok(());
            }
            core.logger.warn(&format!("agent-host: failed to continue {thread_id} after a restart"), Some((&error).into()));
            // A continuation that was ATTEMPTED and failed says so; the orphan message is for a thread that was never eligible.
            core.settle_as_error(&runtime, CONTINUATION_SEND_FAILED_MESSAGE, None).await
        })
    }

    async fn send_continuation(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, continuation: &Continuation) -> Result<()> {
        self.ensure_session(runtime, EnsureSessionOptions { pending_turn_start: true, ..Default::default() }).await?;
        let adapter = self.adapter_for(continuation.adapter_id)?;
        // Promptless where the adapter declares it (Codex) and nothing but the turn was cut; otherwise the prompt that says what was.
        let promptless = adapter.capabilities().promptless_turn_continuation == Some(true) && continuation.promptless_ok;
        let result = adapter
            .send_turn(SendTurnInput {
                thread_id: runtime.id.clone(),
                input: if promptless { String::new() } else { continuation.prompt.clone() },
                attachments: Vec::new(),
                model_selection: None,
                interaction_mode: InteractionMode::Default,
                continuation: promptless.then_some(true),
            })
            .await?;
        let turn_id = result.turn_id.clone();
        self.record_running_turn(runtime, result).await?;
        // The continuation is the one send that bypasses `send_turn_effect`, and a turn resumed from a cursor is the case most likely to wedge: arm the
        // watchdog for it too, or it has no liveness bound at all.
        self.watchdog_for(runtime);
        // 4. Clear the marker on success; in the same head write, the crash resume's count moves onto the turn it started, so a host that dies during it counts
        // on (`prior_crash_attempts`).
        let resumed = continuation.crash_attempt.map(|attempt| CrashResumedTurn { turn_id: turn_id.clone(), attempt, origin: rt::Origin::new() });
        runtime.crash_resumed_turn.replace(resumed);
        // And the loop cap's count onto it, in the same write.
        let continues = with_auto_continue(&continuation.chain, AutoContinue { turn_id, at: self.clock.now_iso(), origin: rt::Origin::new() });
        runtime.auto_continues.replace(Some(continues));
        self.write_marker(runtime, None).await;
        Ok(())
    }
}

/// The orphan predicate: a turn was in flight, or a continuation was prepared and never sent, or an intentional stop marked a running turn that the
/// host's own teardown then settled ([`continues_settled_turn`]). One expression for both of its readers, the boot decision off `meta.json` (`turns:
/// None`) and the full path off the folded state, so the two never disagree in the direction that drops a turn.
pub(crate) fn is_orphaned_head(head: &ThreadHead, turns: Option<&[Turn]>) -> bool {
    is_live_orphan(head) || continues_settled_turn(head, turns)
}

/// Crash-safe resume: how many automatic resumes after unexpected stops this orphan's work has had in a row: the prepared marker's `crash_attempt`
/// when a host died while it resumed, `crash_resumed_turn` when it died during the resumed turn (only while that turn is still the running one). Zero for work
/// no host resumed yet: a deploy's continuation that was cut short starts the count.
pub(crate) fn prior_crash_attempts(head: &ThreadHead, turns: Option<&[Turn]>) -> i64 {
    let marker = head.continue_after_restart.as_ref().filter(|marker| marker.prepared == Some(true));
    let from_marker = marker.and_then(|marker| marker.crash_attempt).unwrap_or(0);
    // Host updates: with no turn running, the resumed turn counts on while it is still the latest: it ended with the subagents it started still at work (the
    // record outlives such a turn), and the host died under them again.
    let counted = |resumed: &&CrashResumedTurn| match &head.session.active_turn_id {
        Some(active_turn_id) => resumed.turn_id == *active_turn_id,
        None => turns.and_then(<[Turn]>::last).is_some_and(|latest| latest.turn_id.as_ref() == Some(&resumed.turn_id)),
    };
    let from_turn = head.crash_resumed_turn.as_ref().filter(counted).map_or(0, |resumed| resumed.attempt);
    from_marker.max(from_turn)
}

/// Whether the thread has a turn after `turn_id`, one the user asked for after it, even one only requested. Positional, as the latest-turn summary reads
/// turns; false for a turn the fold does not list.
pub(crate) fn has_later_turn(turns: Option<&[Turn]>, turn_id: &str) -> bool {
    let turns = turns.unwrap_or_default();
    turns.iter().rposition(|turn| turn.turn_id.as_deref() == Some(turn_id)).is_some_and(|index| index + 1 < turns.len())
}

/// A turn was in flight, or a continuation was prepared and never sent: the session then reads `stopped` once a provider torn down during its start
/// has written its exit.
pub(crate) fn is_live_orphan(head: &ThreadHead) -> bool {
    let session = &head.session;
    matches!(session.status, ThreadSessionStatus::Starting | ThreadSessionStatus::Running)
        || session.active_turn_id.is_some()
        || (matches!(session.status, ThreadSessionStatus::Ready | ThreadSessionStatus::Stopped)
            && head.continue_after_restart.as_ref().is_some_and(|marker| marker.prepared == Some(true)))
}

/// The intentional stop's handover, after the host's teardown wrote what it did: `/stop` marked a running turn (not yet prepared), and the teardown
/// settled that turn `interrupted` and the session `stopped`. The marked turn must still be the thread's LATEST turn (a newer one, even only requested, means
/// the user moved on) and settled `interrupted`: a turn that ended on its own between the mark and the teardown is not continued. And the marker must be STAMPED
/// (`marked_at`): an older host could leave one on a turn its own teardown settled, where it stuck, however old; an unstamped one is cleared, never continued.
/// `turns: None` is the boot decision's read of `meta.json` alone, which cannot tell: every unprepared marker on a settled head is a
/// candidate, folded once and then continued or cleared.
pub(crate) fn continues_settled_turn(head: &ThreadHead, turns: Option<&[Turn]>) -> bool {
    let Some(marker) = head.continue_after_restart.as_ref().filter(|marker| marker.prepared != Some(true)) else { return false };
    if is_live_orphan(head) {
        return false;
    }
    let Some(turns) = turns else { return true };
    marker.marked_at.is_some()
        && turns.last().is_some_and(|latest| {
            // Host updates: a revival names the turn that had ENDED when the stop killed its subagents, still the latest, so nothing came after it.
            latest.turn_id.as_ref() == Some(&marker.turn_id) && (latest.state == TurnState::Interrupted || marker.revival)
        })
}
