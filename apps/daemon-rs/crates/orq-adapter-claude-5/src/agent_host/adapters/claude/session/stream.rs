//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 786-914, 2928-3036): the message loop, its end, and what is read off a raw
//! frame before it is normalised. Started by `start` only.
use super::super::box_launch::is_box_login_refusal;
use super::{ClaudeSession, ClaudeTeardownInput, GoalTranscriptCheck};
use claude_sdk::SDKMessage;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderSessionStatus, RuntimeErrorClass, RuntimeSessionExitKind, RuntimeTurnState};
use rt::{Error, json};
use serde_json::json;
use std::rc::Rc;

impl ClaudeSession {
    pub(super) async fn run_stream(self: Rc<Self>) {
        let query = self.query.borrow().clone();
        let Some(query) = query else { return };
        let failure = loop {
            let message = match query.next().await {
                Ok(Some(message)) => message,
                Ok(None) => break None,
                Err(error) => break Some(error),
            };
            // Never left early: only the stream's own end ends the loop.
            if self.closed.get() {
                continue;
            }
            self.handle_frame(&message).await;
            // The work a frame set off (a goal read, a meter refresh) begins before the next frame is taken.
            rt::promise::after_microtasks(1).await;
        };
        self.handle_stream_end(failure).await;
    }

    async fn handle_frame(self: &Rc<Self>, message: &SDKMessage) {
        // boxes: the provider refused the box's token (it was revoked by a renewal elsewhere). The CLI re-reads its login file before it retries,
        // so a renewed one must land first: asked for at once, never awaited here.
        if let Some(box_) = self.options.box_.as_ref().filter(|_| is_box_login_refusal(message)) {
            let (renewed, logger) = (box_.launch.renew_rejected_login(), self.options.context.logger.clone());
            rt::spawn(async move {
                if let Err(error) = renewed.await {
                    logger.warn("claude: the box's refused login could not be renewed", Some((&error).into()));
                }
            })
            .detach();
        }
        // A shell's last lines are written before its completion frame, but the poll that would read them is 750 ms away. Drain here, BEFORE the
        // frame is normalised: `item.completed` is where ingestion closes the item's tool-output buffer, so anything emitted after it is lost.
        if let Some(settling) = background_shell_settling_task_id(message) {
            self.drain_background_shell(settling).await;
        }
        // Likewise a workflow's agents: a snapshot can end one, and the run's own end ends them all, so their transcripts are read up first and
        // every call they made is on the log before the row that settles them.
        if let Some(settling) = workflow_settling_task_id(message).filter(|id| self.workflow_tails.borrow().contains_key(*id)) {
            self.drain_workflow_tails(settling).await;
        }
        // The drains await file reads: a teardown in the meantime has already closed the thread, and nothing may follow that.
        if self.closed.get() {
            return;
        }
        // The two moments the window genuinely moved: a turn just ended, and a compaction just rewrote the transcript. The turn id is read BEFORE
        // the frame settles the turn, so the refresh's answer, which lands after an await, is attributed to the turn it was asked for and never
        // to a turn the user started in the meantime.
        let refreshes_context_window = moves_context_window(message);
        // A goal's met / impossible verdict is written to the transcript at the turn end and nowhere else (goals §6.1.4). Read after the frame, so
        // the turn's own events are out first, and against the turn that ended, read before the frame settles it.
        let ends_turn = message.type_() == "result";
        // The CLI's helpers: its children at its first `init` (its MCP servers, before any tool of the turn ran), then, at each turn's end, what
        // those helpers started since.
        if ends_turn || is_system_init(message) {
            self.record_helpers();
        }
        let active_turn_id = self.active_turn_id();
        self.emit(self.normalizer.handle_message(message));
        if refreshes_context_window {
            // The boundary's own `post_tokens` row has already gone out above; this refines it with the CLI's own accounting a moment later, and
            // never blocks the loop.
            self.refresh_context_usage(active_turn_id.clone());
        }
        if ends_turn {
            self.check_goal_transcript(GoalTranscriptCheck { at_turn_end: true, turn_id: active_turn_id });
        }
        self.note_activity();
    }

    async fn handle_stream_end(self: &Rc<Self>, failure: Option<Error>) {
        if self.closed.get() {
            return;
        }
        if let Some(failure) = failure.filter(|failure| !is_interrupt_like_error(failure)) {
            let excerpt = self.stderr.excerpt();
            let message = format!("Claude runtime stream failed: {}", failure.message());
            let text = if excerpt.is_empty() { message.clone() } else { format!("{message}\n{excerpt}") };
            self.emit(vec![self.normalizer.error(&text, RuntimeErrorClass::TransportError, Some(json!({ "excerpt": excerpt })), None)]);
            self.teardown(ClaudeTeardownInput {
                reason: message.clone(),
                status: ProviderSessionStatus::Error,
                exit_kind: RuntimeSessionExitKind::Error,
                recoverable: true,
                turn_state: Some(RuntimeTurnState::Failed),
                turn_error: Some(message),
                emit_exit: None,
            })
            .await;
            return;
        }
        let stopped = self.host_initiated_stop.get();
        self.teardown(ClaudeTeardownInput {
            reason: "Claude runtime stream ended.".to_owned(),
            status: if stopped { ProviderSessionStatus::Stopped } else { ProviderSessionStatus::Error },
            exit_kind: if stopped { RuntimeSessionExitKind::Graceful } else { RuntimeSessionExitKind::Error },
            recoverable: true,
            turn_state: Some(RuntimeTurnState::Interrupted),
            turn_error: Some("Claude runtime stream ended.".to_owned()),
            emit_exit: None,
        })
        .await;
    }

    /// Note what the CLI's helpers are now, for the leftover sweep.
    pub(super) fn record_helpers(&self) {
        let leftovers = self.leftovers.borrow().clone();
        if let Some(leftovers) = leftovers {
            leftovers.record_helpers().detach();
        }
    }
}

/// The task id whose tail must be drained before this frame is handed to the normaliser: a completion notification, or a `task_updated` that
/// settles the task. Read off the raw frame rather than the normalised event, because the drain has to happen BEFORE normalisation.
fn background_shell_settling_task_id(message: &SDKMessage) -> Option<&str> {
    let task_id = message.str("task_id").filter(|_| message.type_() == "system")?;
    let settles = match message.subtype()? {
        "task_notification" => true,
        "task_updated" => matches!(json::get_str(message, &["patch", "status"]), Some("completed" | "failed" | "killed")),
        _ => false,
    };
    settles.then_some(task_id)
}

/// The workflow whose agents' transcripts must be read up before this frame is normalised: whatever settles a task (a workflow's run is a task),
/// and a snapshot: the one that says an agent is done must not beat that agent's last calls to the log.
fn workflow_settling_task_id(message: &SDKMessage) -> Option<&str> {
    background_shell_settling_task_id(message).or_else(|| {
        let snapshot =
            message.type_() == "system" && message.subtype() == Some("task_progress") && message.get("workflow_progress").is_some_and(|p| p.is_array());
        message.str("task_id").filter(|_| snapshot)
    })
}

/// The frames after which the context window has genuinely moved, and which therefore earn an authoritative `get_context_usage` refresh: a
/// settled turn and a completed compaction. Everything else is covered by the stream's own `message_delta` usage.
fn moves_context_window(message: &SDKMessage) -> bool {
    message.type_() == "result" || (message.type_() == "system" && message.subtype() == Some("compact_boundary"))
}

/// A stream that ended because we interrupted it is not a failure.
fn is_interrupt_like_error(error: &Error) -> bool {
    let message = error.message().to_lowercase();
    ["abort", "request was aborted", "interrupted by user", "closed"].iter().any(|part| message.contains(part))
}

/// The CLI's `system/init` frame: its MCP servers are started, no tool of the turn has run.
fn is_system_init(message: &SDKMessage) -> bool {
    message.type_() == "system" && message.subtype() == Some("init")
}
