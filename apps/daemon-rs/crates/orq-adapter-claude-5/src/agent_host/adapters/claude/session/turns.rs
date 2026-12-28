//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 133-134, 2141-2354): a turn sent or steered, compaction, background work
//! and the interrupt.
use super::super::async_queue::create_deferred;
use super::ClaudeSession;
use claude_sdk::Query;
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::ClaudeResumeCursor;
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::ClaudeTurnStart;
use orq_adapter_claude_4::agent_host::adapters::claude::deps::CLAUDE_COMPACT_DEADLINE_MS;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AttachmentRef, InteractionMode, ModelSelection, ProviderSessionStatus, RuntimeTurnState};
use rt::{Deferred, Error, Promise, Result};
use std::rc::Rc;

/// The literal turn a `/compact` compaction sends (`compaction`).
const COMPACT_COMMAND: &str = "/compact";

/// [`ClaudeSession::send_turn`]'s argument.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeSendTurnInput {
    pub text: String,
    pub attachments: Vec<AttachmentRef>,
    pub model_selection: Option<ModelSelection>,
    pub interaction_mode: InteractionMode,
}

/// What a send answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeSentTurn {
    /// The new turn's id, or the steered one's.
    pub turn_id: String,
    pub resume_cursor: Option<ClaudeResumeCursor>,
}

impl ClaudeSession {
    /// Start a turn. While a real one runs the message is a steer: it is queued into the live agent loop and the work continues as the SAME turn.
    /// A stale SYNTHETIC turn (background output between prompts) is closed first instead. Fails on a closed session, and when an attachment
    /// cannot be read.
    pub fn send_turn(self: &Rc<Self>, input: ClaudeSendTurnInput) -> Promise<Result<ClaudeSentTurn>> {
        let this = self.clone();
        rt::spawn(async move { this.run_send_turn(input).await })
    }

    /// `/compact` as an ordinary turn, awaited to a terminal turn state, within `CLAUDE_COMPACT_DEADLINE_MS`.
    pub fn compact(self: &Rc<Self>) -> Promise<Result<()>> {
        let this = self.clone();
        rt::spawn(async move {
            this.send_turn(ClaudeSendTurnInput {
                text: COMPACT_COMMAND.to_owned(),
                attachments: Vec::new(),
                model_selection: None,
                interaction_mode: InteractionMode::Default,
            })
            .await?;
            // The deferred belongs to the turn `send_turn` just opened (or to the live one it steered into), so it is read AFTER the send rather
            // than before.
            let settled = this.turn_settled.borrow().clone();
            let Some(settled) = settled else { return Ok(()) };
            // Bounded like every other wait on a child. A `/compact` whose CLI keeps streaming status frames but never emits a terminal
            // `result` would otherwise leave the host's `compacting` latch set forever, and every message the user sent afterwards would queue
            // silently with no error and no recovery short of restarting the host.
            let deadline = DeadlineOptions::new("claude/compact", CLAUDE_COMPACT_DEADLINE_MS).on_timeout(move || {
                let message = "Claude did not finish compacting in time; the compaction was abandoned.";
                this.emit(vec![this.normalizer.warning(message, None, None)]);
            });
            with_deadline(settled_ok(settled), deadline).await
        })
    }

    /// The user's Ctrl+B: move the running foreground call(s) to the background. The CLI answers each blocked tool call with a "running in the
    /// background" result and the turn continues; the task then shows up in `background_tasks_changed` / `task_started` (`local_bash`) and the
    /// roster lists it as a background row. Nothing to move answers `false`.
    pub fn background_tasks(self: &Rc<Self>, tool_use_id: Option<&str>) -> Promise<Result<bool>> {
        let (this, tool_use_id) = (self.clone(), tool_use_id.map(str::to_owned));
        rt::spawn(async move {
            let Some(query) = this.live_query() else {
                return Err(Error::new("No live Claude session to background work in."));
            };
            if this.normalizer.turn_state().is_none() {
                return Ok(false);
            }
            let deadline = DeadlineOptions::new("claude/background_tasks", AGENT_HOST_DEADLINES.cancel_ms);
            with_deadline(query.background_tasks(tool_use_id.as_deref()), deadline).await
        })
    }

    /// Stop ONE background task (a workflow run, a subagent, a shell) with the SDK's `stop_task` control, leaving the turn and every other task
    /// running. The CLI then reports the task `killed` and `stopped` (fixtures README observation 24e), which closes its roster row like any other
    /// stop. The initialize option `perTaskStopAffordance` stays off: it would change what the session-scoped Stop
    /// ([`Self::interrupt_turn`]) kills.
    pub fn stop_task(self: &Rc<Self>, task_id: &str) -> Promise<Result<()>> {
        let (this, task_id) = (self.clone(), task_id.to_owned());
        rt::spawn(async move {
            let Some(query) = this.live_query() else {
                return Err(Error::new("No live Claude session to stop a task in."));
            };
            // Before the control goes out: a stop that times out may still have
            // landed, and the mark it left is what a later resume trips on.
            if this.normalizer.stop_may_mark_subagent(&task_id) {
                this.subagent_stopped.set(true);
            }
            let deadline = DeadlineOptions::new("claude/stop_task", AGENT_HOST_DEADLINES.cancel_ms);
            with_deadline(query.stop_task(&task_id), deadline).await
        })
    }

    /// Interrupt has **two** scopes. Never fails.
    ///
    /// turn-scoped: an interrupt that NAMES a turn is a no-op when that turn is no longer the active one, so a Stop that races a settling
    /// turn cannot kill the next one.
    ///
    /// session-scoped: *"`/interrupt` is also the only way to stop background work, and it stops all of it. It is addressed to the session,
    /// not to a turn, so it is **valid with no turn running**"*. The client omits `turnId` whenever the session is not `running`, and this must
    /// then kill every live subagent, background shell and watch loop. Returning early here left the fleet running and the client's "Stopping…"
    /// latch set forever, because `backgroundLiveness` never dropped to `null`.
    ///
    /// T3 does the same by construction: its `interruptTurn` **is** `stopSessionInternal` (`ClaudeAdapter.ts:5289-5297`), i.e. unconditional.
    pub fn interrupt_turn(self: &Rc<Self>, turn_id: Option<&str>) -> Promise<()> {
        let (this, turn_id) = (self.clone(), turn_id.map(str::to_owned));
        rt::spawn(async move {
            if let Some(reason) = this.run_interrupt(turn_id.as_deref()).await {
                this.stop(Some(reason)).await;
            }
        })
    }

    async fn run_send_turn(self: &Rc<Self>, input: ClaudeSendTurnInput) -> Result<ClaudeSentTurn> {
        if self.closed.get() {
            return Err(Error::new("The Claude session is no longer running."));
        }
        let current = self.normalizer.turn_state();
        let steering = current.as_ref().filter(|turn| !turn.synthetic).map(|turn| turn.turn_id.clone());
        if current.is_some() && steering.is_none() {
            self.emit(self.normalizer.complete_turn(RuntimeTurnState::Completed, None, None));
        }

        self.apply_model_selection(input.model_selection.as_ref()).await;
        self.apply_interaction_mode(input.interaction_mode).await;

        // Skills are re-scanned on EVERY send: they are added and switched off mid-session and the scan is a few directory reads.
        let skills = self.discover_skills().await;
        let message = self.build_user_message(&input.text, &input.attachments, &skills).await?;
        // A Stop beside this send may have closed the session meanwhile: a turn opened on it never settles.
        if self.closed.get() {
            return Err(Error::new("The Claude session is no longer running."));
        }

        let turn_id = if let Some(turn_id) = steering {
            self.prompt_queue.push(message);
            turn_id
        } else {
            let turn_id = self.options.context.ids.uuid();
            // A new turn supersedes a verdict re-read still pending for the last one: its own turn end walks the transcript on from there.
            self.cancel_verdict_reread();
            self.turn_settled.replace(Some(create_deferred()));
            self.emit(self.normalizer.begin_turn(ClaudeTurnStart {
                turn_id: turn_id.clone(),
                model: self.current_model.borrow().clone(),
                effort: self.current_effort.get().map(|effort| effort.as_str().to_owned()),
                synthetic: false,
                anchor_uuid: None,
            }));
            self.update_record(|record| {
                record.status = ProviderSessionStatus::Running;
                record.active_turn_id = Some(turn_id.clone());
            });
            self.prompt_queue.push(message.with("uuid", turn_id.as_str()));
            turn_id
        };

        self.note_activity();
        self.start_watchdog();
        Ok(ClaudeSentTurn { turn_id, resume_cursor: self.current_cursor() })
    }

    /// The query, while the session is open.
    fn live_query(&self) -> Option<Rc<dyn Query>> {
        self.query.borrow().clone().filter(|_| !self.closed.get())
    }

    /// The graceful interrupt; the reason to stop the session instead, when that is what it takes.
    async fn run_interrupt(&self, turn_id: Option<&str>) -> Option<&'static str> {
        if self.closed.get() {
            return None;
        }
        let active = self.active_turn_id();
        if turn_id.is_some() && turn_id != active.as_deref() {
            // Named a turn that is no longer running: deliberately nothing.
            return None;
        }
        if active.is_none() {
            // Session-scoped Stop with no running turn. The CLI keeps subagents, background shells and watch loops alive inside its own process
            // after a turn settles, and closing the query is the only thing that reaches them: `teardown` closes every live task `stopped` on the
            // way out, so the roster and the liveness registry clear.
            return Some("Stop: background work stopped.");
        }

        // Settle before the interrupt reaches the provider: a transport that answers server requests inline is blocked by an open prompt.
        self.emit(self.cancel_pending_requests());

        let settled = self.turn_settled.borrow_mut().get_or_insert_with(create_deferred).clone();

        let query = self.query.borrow().clone();
        let deadline = DeadlineOptions::new("claude/interrupt", AGENT_HOST_DEADLINES.cancel_ms);
        let receipt = match query.map(|query| with_deadline(query.interrupt(), deadline)) {
            Some(interrupted) => interrupted.await.ok(),
            None => None,
        };
        // The interrupt RPC is the graceful path; without an answer the hard one follows.
        let Some(receipt) = receipt else { return Some("Stop: the Claude CLI did not acknowledge the interrupt.") };

        // `still_queued` is the `interrupt_receipt_v1` contract: uuids of async user messages that WILL still run unless cancelled first (fixtures
        // README observation 14). Stop means stop, so anything left queued escalates to closing the query, which is "interrupt is a process
        // kill", now reached only when it is actually needed.
        if receipt.is_some_and(|receipt| !receipt.still_queued.is_empty()) {
            return Some("Stop: queued work remained after the interrupt.");
        }

        let deadline = DeadlineOptions::new("claude/interrupt/settle", AGENT_HOST_DEADLINES.cancel_ms);
        let ended = with_deadline(settled_ok(settled), deadline).await;
        ended.err().map(|_| "Stop: the turn did not settle after the interrupt.")
    }
}

async fn settled_ok(settled: Deferred<()>) -> Result<()> {
    settled.promise().await;
    Ok(())
}
