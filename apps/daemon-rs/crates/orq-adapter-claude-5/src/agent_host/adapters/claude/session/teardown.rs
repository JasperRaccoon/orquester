//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 1568-1769, 2356-2392): the one teardown and the host's stop.
use super::ClaudeSession;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderSessionStatus, RuntimeSessionExitKind, RuntimeTurnState, SessionExitedPayload};
use rt::Promise;
use std::rc::Rc;

/// [`ClaudeSession::teardown`]'s argument.
#[derive(Clone, Debug)]
pub struct ClaudeTeardownInput {
    pub reason: String,
    /// `Stopped` or `Error`.
    pub status: ProviderSessionStatus,
    pub exit_kind: RuntimeSessionExitKind,
    /// How an open turn ends: `Interrupted` (the default) or `Failed`.
    pub turn_state: Option<RuntimeTurnState>,
    /// `reason` when absent.
    pub turn_error: Option<String>,
}

impl ClaudeSession {
    /// A dead child never leaves a running turn. Pending requests are settled **before** the process is signalled,
    /// then every live task is closed `stopped`, then the turn is settled, and `session.exited` is the very last event.
    ///
    /// ONE teardown per session; a second call joins the first. It awaits the goal reads in flight, so a replacement started before it ends
    /// would get this session's `session.exited` and `on_closed` after its own events: wait on [`Self::until_closed`] first.
    pub fn teardown(self: &Rc<Self>, input: ClaudeTeardownInput) -> Promise<()> {
        if let Some(done) = self.teardown_done.borrow().clone() {
            return done;
        }
        if self.closed.get() {
            // Closed without a teardown: the spawn failure in `start`, which emits its own `session.exited` and runs `on_closed` itself.
            return Promise::resolved(());
        }
        let this = self.clone();
        let done = rt::spawn(async move { this.run_teardown(input).await });
        self.teardown_done.replace(Some(done.clone()));
        done
    }

    /// Up to its first wait it runs within [`Self::teardown`]'s call: `closed` is set before that answers.
    async fn run_teardown(self: &Rc<Self>, input: ClaudeTeardownInput) {
        self.closed.set(true);
        self.session_tools_life.abort();
        self.clear_watchdog();
        if let Some(timer) = self.goal_flush_timer.take() {
            timer.clear();
        }
        self.cancel_verdict_reread();

        self.emit(self.cancel_pending_requests());
        // Nothing is tailed past the session: `close_live_tasks` below closes each shell's item, and a poll that outlived its session would emit
        // into a thread whose turn is already settled.
        self.stop_all_background_shells();
        self.stop_all_workflow_tails();
        // A CLI that never saw a turn has only helpers: recorded now, if it still lives (after a turn, this only follows what the helpers recorded
        // at its `init` started since).
        self.record_helpers();
        self.close_query();
        let leftovers = self.leftovers.borrow().clone();
        if let Some(leftovers) = leftovers {
            leftovers.sweep().detach();
        }
        self.prompt_queue.close();

        self.emit(self.normalizer.close_live_tasks());
        if self.normalizer.turn_state().is_some() {
            let state = input.turn_state.unwrap_or(RuntimeTurnState::Interrupted);
            let error = input.turn_error.as_deref().unwrap_or(&input.reason);
            self.emit(self.normalizer.complete_turn(state, Some(error), None));
        }
        let turn_settled = self.turn_settled.borrow().clone();
        if let Some(settled) = turn_settled {
            settled.resolve(());
        }

        self.update_record(|record| {
            record.status = input.status;
            record.active_turn_id = None;
            if input.status == ProviderSessionStatus::Error {
                record.last_error = Some(input.reason.clone());
            }
        });

        // A goal met at the turn end that just settled is only in the transcript; a stop right behind that `result` must not lose it.
        // Bounded, after the turn's own events.
        self.settle_goal_work().await;
        // The background work a `waiting-background` goal waited on dies with this process, and a throttled `progress` has no timer left to flush
        // it: both go out now, still before `session.exited`.
        self.emit(self.normalizer.goal_at_session_end());
        self.goal_output_open.set(false);

        // The CLI is gone: its launch files (secrets) go with it, before the next start may write them.
        self.remove_profile_files().await;
        // boxes: its MCP bridge registrations and its token tracking go too.
        if let Some(box_) = &self.options.box_ {
            box_.launch.close().await;
        }

        self.emit(vec![self.normalizer.session_exited(SessionExitedPayload {
            reason: Some(input.reason),
            ..SessionExitedPayload::new(true, input.exit_kind)
        })]);
        (self.options.on_closed)(self);
    }

    /// End the CLI. It may already be gone; the exit watcher decides the outcome.
    pub(super) fn close_query(&self) {
        let query = self.query.borrow().clone();
        if let Some(query) = query {
            query.close();
        }
    }

    /// Settles once this session has fully exited (`session.exited` emitted and `on_closed` run), or at once for a session that is not closing.
    /// Nothing may start this thread's next session before it does.
    pub fn until_closed(&self) -> Promise<()> {
        self.teardown_done.borrow().clone().unwrap_or_else(|| Promise::resolved(()))
    }

    /// A host-initiated stop: the process really does go away. On a session already closing (its stream ended, a watchdog fired, another stop) it
    /// waits for that teardown instead: "stopped" means FULLY exited, because the caller may be about to start this thread's next session.
    /// `reason`: `Session stopped.` when absent.
    pub fn stop(self: &Rc<Self>, reason: Option<&str>) -> Promise<()> {
        if self.closed.get() {
            return self.until_closed();
        }
        let reason = reason.unwrap_or("Session stopped.").to_owned();
        let this = self.clone();
        rt::spawn(async move {
            this.host_initiated_stop.set(true);
            this.teardown(ClaudeTeardownInput {
                reason: reason.clone(),
                status: ProviderSessionStatus::Stopped,
                exit_kind: RuntimeSessionExitKind::Graceful,
                turn_state: Some(RuntimeTurnState::Interrupted),
                turn_error: Some(reason),
            })
            .await;
            // The stream loop ends once the query is closed; wait so a caller that stops and immediately restarts cannot race two loops on one
            // thread.
            let stream_done = this.stream_done.borrow().clone().unwrap_or_else(|| Promise::resolved(()));
            let deadline = DeadlineOptions::new("claude/stop", AGENT_HOST_DEADLINES.cancel_ms);
            let _ = with_deadline(
                async move {
                    stream_done.await;
                    Ok(())
                },
                deadline,
            )
            .await;
        })
    }
}
