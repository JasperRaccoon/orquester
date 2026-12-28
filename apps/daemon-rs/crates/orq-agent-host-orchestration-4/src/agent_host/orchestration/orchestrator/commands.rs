//! Commands: each one's invariants and the events it decides to, behind its receipt (orchestrator.ts 723–732, 3637–4743, 10521–10548,
//! 10628–10649).
use super::commit::{ActivityInput, PersistSessionOptions};
use super::effects::{AttachmentsByQuestionId, answer_message_text};
use super::session::RestartBlocker;
use super::state::*;
use super::*;
use indexmap::IndexSet;
use orq_agent_host_boxes_1::agent_host::adapter::{ApprovalResponseOptions, GoalCommandOptions, HostGoalCommand};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::{
    AgentChatCommandError, command_rejected, compaction_unavailable, invalid_command, replay_recorded_rejection,
};
use orq_agent_host_orchestration_1::agent_host::orchestration::validate::{
    idle_compaction_of, parse_answers, parse_approval_decision, parse_attachments, parse_attachments_by_question_id, parse_composer_context,
    parse_decline_approvals, parse_interaction_mode, parse_model_selection, parse_optional_turn_id, parse_request_id, parse_runtime_mode,
    parse_target_turn_count, parse_task_id, parse_turn_input, require_body, require_command_id,
};
use orq_agent_host_orchestration_2::agent_host::orchestration::events::{EventBuilderOptions, MakeActivityInput, describe_failure, make_activity};
use orq_agent_host_orchestration_3::agent_host::orchestration::session_policy::model_selection_equals;
use orq_agent_host_orchestration_3::agent_host::orchestration::slash::{
    COMPACT_COMMAND_TEXT, blocked_provider_command_message, is_host_native_compact, parse_host_goal_command,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    APPROVAL_ALREADY_ANSWERED_REASON, APPROVAL_ARRIVED_REASON, AdapterGoalCommand, AgentChatErrorCode, ApprovalDecision, AttachmentRef,
    COMMANDS_ALLOWED_IN_ERROR_STATE, CommandReceipt, CommandReceiptError, CommandReceiptStatus, ComposerContextRecord, DomainEventMetadata,
    IDLE_COMPACTION_SENT_BY, ModelSelection, QUESTION_ALREADY_ANSWERED_REASON, REDIRECT_COMPACT_REASON, STOP_CASCADED_ACTIVITY_KIND,
    SUBAGENT_FEEDBACK_ATTACHMENTS_REASON, TASK_STOP_FAILED_ACTIVITY_KIND, TASK_STOP_REQUESTED_ACTIVITY_KIND, ThreadActivityAppendedPayload,
    ThreadActivityTone, ThreadApprovalResponseRequestedPayload, ThreadCheckpointRevertRequestedPayload, ThreadItem, ThreadMessageRole,
    ThreadMessageSentBy, ThreadMessageSentPayload, ThreadMetaUpdatedPayload, ThreadRuntimeModeSetPayload, ThreadSessionSetPayload,
    ThreadSessionState, ThreadSessionStatus, ThreadTurnInterruptRequestedPayload, ThreadTurnStartRequestedPayload,
    ThreadUserInputResponseRequestedPayload, TurnState, UserInputResponseMode, current_interaction_mode, is_plan_implementation_message, parse_caused_by, parse_interrupt_cause,
    started_turns, stop_cascaded_summary, task_stop_refusal,
};
use serde_json::{Map, json};

/// A `/goal …` message ([`Core::decide_goal_command`]).
pub(crate) struct GoalRequest {
    /// The message as typed.
    pub input: String,
    pub command: HostGoalCommand,
    pub context: Option<Vec<ComposerContextRecord>>,
    pub model_selection: Option<ModelSelection>,
}

/// An event of the command, at `occurred_at` or now.
fn under(command_id: &str, occurred_at: Option<&str>) -> EventBuilderOptions {
    EventBuilderOptions { command_id: Some(command_id.to_owned()), occurred_at: occurred_at.map(str::to_owned), ..Default::default() }
}

/// [`under`], with the request it answers in the metadata.
fn answering(command_id: &str, occurred_at: Option<&str>, request_id: &str) -> EventBuilderOptions {
    let metadata = DomainEventMetadata { request_id: Some(request_id.to_owned()), ..Default::default() };
    EventBuilderOptions { metadata, ..under(command_id, occurred_at) }
}

/// An `info` row the host writes.
fn info_row(
    id: String,
    activity_kind: &str,
    summary: impl Into<String>,
    payload: Value,
    turn_id: Option<&str>,
    created_at: &str,
) -> ThreadActivityAppendedPayload {
    let activity = make_activity(MakeActivityInput {
        id,
        tone: ThreadActivityTone::Info,
        activity_kind: activity_kind.to_owned(),
        summary: summary.into(),
        payload,
        turn_id: turn_id.map(str::to_owned),
        created_at: created_at.to_owned(),
        status: None,
    });
    ThreadActivityAppendedPayload { activity: Rc::new(activity), origin: rt::Origin::new() }
}

impl Core {
    /// The approvals a redirect declines (`declineApprovals`): every pending approval nobody has answered yet, when the user saw them all. One already
    /// answered (resolved, or its answer committed and the provider's resolution still on its way) is skipped: declining it too would answer it twice.
    /// Refused when an unanswered approval is pending that `listed` does not name: it arrived after the user sent, and they have not read it.
    pub(crate) fn redirect_declines(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, listed: Option<&[String]>) -> Result<Vec<String>> {
        let Some(listed) = listed else { return Ok(Vec::new()) };
        let state = runtime.state.borrow();
        let answered = state.answered_approvals.as_deref();
        let open = state.pending.approvals.iter().filter(|approval| !answered.is_some_and(|answered| answered.contains_key(&approval.request_id)));
        let open: Vec<String> = open.map(|approval| approval.request_id.clone()).collect();
        if open.iter().any(|request_id| !listed.contains(request_id)) {
            return Err(command_rejected(APPROVAL_ARRIVED_REASON).into());
        }
        Ok(open)
    }

    /// The declined approvals that are a subagent's (`PendingApproval::requesting_agent_id`) on an adapter that hands a denial's text to the agent that
    /// asked (`AdapterCapabilities::approval_feedback_to_subagents`): those get the user's words.
    pub(crate) fn subagent_feedback_requests(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        declined: &[String],
    ) -> IndexSet<String> {
        if declined.is_empty() {
            return IndexSet::new();
        }
        if self.adapter(head.adapter).and_then(|adapter| adapter.capabilities().approval_feedback_to_subagents) != Some(true) {
            return IndexSet::new();
        }
        let state = runtime.state.borrow();
        let approvals = state.pending.approvals.iter();
        let asked_by_agents = approvals.filter(|approval| declined.contains(&approval.request_id) && approval.requesting_agent_id.is_some());
        asked_by_agents.map(|approval| approval.request_id.clone()).collect()
    }

    /// A turn runs, or one is on its way to the provider.
    pub(crate) fn turn_is_active(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> bool {
        if self.current_session(runtime).active_turn_id.is_some() {
            return true;
        }
        runtime.state.borrow().turns.iter().any(|turn| !turn.state.is_settled())
    }

    /// The `/turn` delivery preconditions (`ifIdle`; `ifReady` allows a steer). Both exclude startup, compaction and open requests. Only `ifReady` accepts
    /// an active turn, and only once the provider has assigned it an id for steering.
    pub(crate) fn thread_ready_for_delivery(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, allow_steer: bool) -> bool {
        let session = self.current_session(runtime);
        if session.status == ThreadSessionStatus::Starting {
            return false;
        }
        if (!allow_steer || session.active_turn_id.is_none()) && (self.turn_is_active(runtime) || session.status == ThreadSessionStatus::Running) {
            return false;
        }
        if self.compaction_in_the_way(runtime) {
            return false;
        }
        let state = runtime.state.borrow();
        state.pending.approvals.is_empty() && state.pending.user_inputs.is_empty()
    }

    /// A compaction runs, or turns are queued behind one.
    fn compaction_in_the_way(&self, runtime: &ThreadRuntime) -> bool {
        runtime.compacting.borrow().is_some() || !runtime.queued_turns.borrow().is_empty()
    }

    /// Idle compaction: the daemon's own `/compact`, sent before the chat's prompt cache expires. Refused before anything is committed, and so with no
    /// receipt, unless `turn_id` is still the latest turn, settled `completed`, and the chat is idle as a delivery reads it. A chat that moved on since
    /// the daemon looked is never compacted under the user. Every refusal is an [`idle_compaction_refusal`].
    pub(crate) fn decide_idle_compaction(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, command_id: &str, turn_id: &str) -> Result<Decision> {
        let still_latest = {
            let state = runtime.state.borrow();
            state.turns.last().is_some_and(|latest| latest.turn_id.as_deref() == Some(turn_id) && latest.state == TurnState::Completed)
        };
        if !still_latest {
            return Err(idle_compaction_refusal("The chat moved on since this idle compaction was scheduled.").into());
        }
        if !self.thread_ready_for_delivery(runtime, false) {
            return Err(idle_compaction_refusal("The chat is not idle; the idle compaction waits for its next idle point.").into());
        }
        self.decide_compaction(runtime, command_id, COMPACT_COMMAND_TEXT, Some(IDLE_COMPACTION_SENT_BY)).map_err(|error| {
            // Every refusal of an idle compaction is of the moment: none may become this id's receipt.
            match error.downcast_ref::<AgentChatCommandError>() {
                Some(refusal) => idle_compaction_refusal(refusal.message.clone()).into(),
                None => error,
            }
        })
    }

    /// `/compact`, the command or the message.
    pub(crate) fn decide_compaction(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        command_id: &str,
        text: &str,
        sent_by: Option<ThreadMessageSentBy>,
    ) -> Result<Decision> {
        let session = self.current_session(runtime);
        let has_user_message = {
            let state = runtime.state.borrow();
            state.items.iter().any(|item| item.as_message().is_some_and(|message| message.role == ThreadMessageRole::User))
        };
        if !has_user_message {
            return Err(command_rejected("Context compaction requires an existing conversation.").into());
        }
        // A compaction in flight, or turns queued behind one, is named first: it ends by itself, and a goal command waits for it too (the account-switch
        // gate names it first for the same reason).
        if self.compaction_in_the_way(runtime) {
            return Err(compaction_unavailable("Context compaction is unavailable while a provider turn is running.").into());
        }
        if matches!(session.status, ThreadSessionStatus::Starting | ThreadSessionStatus::Running) || self.turn_is_active(runtime) {
            // Under a continuing goal, waiting for the turn to finish is useless advice, the provider starts the next one by itself. Except a
            // goal held for an Orquester update: it is paused already and starts no next turn, so this turn ending is exactly what to wait for.
            let head = self.head_of(runtime);
            let adapter = head.as_ref().and_then(|head| self.adapter(head.adapter));
            let goal_goes_on = head.is_some_and(|head| self.goal_continuing_now(runtime, &head, adapter.as_ref())) && !self.goal_held(runtime, adapter.as_ref());
            return Err(compaction_unavailable(if goal_goes_on {
                "Pause the goal before compacting."
            } else {
                "Context compaction is unavailable while a provider turn is running."
            })
            .into());
        }
        let message_id = self.ids.message_id("user:");
        let occurred_at = self.clock.now_iso();
        // Persisted verbatim and rendered as a compaction marker.
        let message = ThreadMessageSentPayload { sent_by, ..ThreadMessageSentPayload::new(message_id.clone(), ThreadMessageRole::User, text) };
        let (core, runtime) = (self.clone(), runtime.clone());
        Ok(Decision {
            events: vec![self.build_event.build(&runtime.id, message, under(command_id, Some(&occurred_at)))],
            schedule: Some(Box::new(move || {
                // Claimed synchronously, so a `/turn` committed a moment later is queued rather than dispatched into an uncompacted conversation.
                let compaction = Rc::new(RunningCompaction::new());
                *runtime.compacting.borrow_mut() = Some(compaction.clone());
                let (doer, on) = (core.clone(), runtime.clone());
                core.run_effect(&runtime, effect(move || async move { doer.compact_effect(&on, message_id, &compaction).await })).detach();
            })),
            effect: None,
        })
    }

    /// A `/goal …` the host parsed is a goal command, not a turn.
    ///
    /// The user's text is committed as their message, on the running turn when there is one, exactly like a steer's, and **no
    /// `thread.turn-start-requested`**: the host starts no turn, so no pending row opens for one. Any turn Codex then starts by itself (a goal set active
    /// continues at once) arrives as a provider-initiated turn and is recorded by the fold's adoption path like any other.
    ///
    /// Refused, before anything is committed, while a compaction runs or turns are queued behind one, the same moment `decide_compaction` refuses at: the
    /// effect queue would otherwise run the command after messages the user sent later, or after a compaction that failed and dropped them.
    pub(crate) fn decide_goal_command(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        command_id: &str,
        request: GoalRequest,
    ) -> Result<Decision> {
        if self.compaction_in_the_way(runtime) {
            return Err(invalid_command("Wait for the compaction to finish before changing the goal.").into());
        }
        let GoalRequest { input, command, context, model_selection } = request;
        let occurred_at = self.clock.now_iso();
        let mut events = Vec::new();
        // A model picked together with the command is recorded exactly as a turn records it, so the next turn Orquester starts runs on it, AND handed to the
        // goal command: the provider starts a goal's turns by itself (Codex), on the thread's own settings, and the adapter applies the new model before
        // the goal request so those turns run on it too.
        let changed_model = model_selection.filter(|selection| !model_selection_equals(Some(selection), Some(&head.model_selection)));
        if let Some(changed_model) = &changed_model {
            let meta = ThreadMetaUpdatedPayload { model_selection: Some(changed_model.clone()), ..Default::default() };
            events.push(self.build_event.build(&runtime.id, meta, under(command_id, Some(&occurred_at))));
        }
        let message = ThreadMessageSentPayload {
            // As typed: the command is the provider's business, the bubble the user's.
            turn_id: self.current_session(runtime).active_turn_id,
            context,
            ..ThreadMessageSentPayload::new(self.ids.message_id("user:"), ThreadMessageRole::User, input)
        };
        events.push(self.build_event.build(&runtime.id, message, under(command_id, Some(&occurred_at))));
        let (core, runtime) = (self.clone(), runtime.clone());
        Ok(Decision {
            events,
            schedule: Some(Box::new(move || {
                let (doer, on) = (core.clone(), runtime.clone());
                let goal_options = GoalCommandOptions { model_selection: changed_model, ..Default::default() };
                core.run_effect(&runtime, effect(move || async move { doer.goal_command_effect(&on, command, goal_options).await })).detach();
            })),
            effect: None,
        })
    }

    /// The decider: one command's invariants checked against the thread as it stands, and what it appends and starts. Runs on the command queue; writes
    /// nothing itself.
    ///
    /// Async for one branch only: a message-mode `answer` resolves its attachment paths before its events are built, because the text naming them commits
    /// together with the resolved activity. Safe because `command` calls this inside the thread's command queue, the queue every `commit` and
    /// `append` takes, so nothing can move `runtime.state` across the await. That guarantee stops at the command queue: the fields the effect queue
    /// writes (`bound`, `compacting`, `queued_turns`, …) are not covered, so read them before the await or in `schedule`.
    pub(crate) async fn decide(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        name: AgentChatCommandName,
        body: &Map<String, Value>,
        command_id: &str,
    ) -> Result<Decision> {
        let head = self.require_head(runtime)?;
        let session = self.current_session(runtime);

        // 409 for any command against a thread in `error` except `/session/stop` and `/revert`: without that carve-out a wedged session is unrecoverable.
        // A new message is let through too, unless the log itself is unreadable: its send path restarts the errored session from the persisted cursor
        // (`ensure_session`), which is what "Send a new message to continue", the notice a restart that could not continue a turn writes, promises.
        if (session.status == ThreadSessionStatus::Error || runtime.parse_error.is_some())
            && !COMMANDS_ALLOWED_IN_ERROR_STATE.contains(&name)
            && !(name == AgentChatCommandName::Turn && runtime.parse_error.is_none())
        {
            return Err(command_rejected("This thread's session is in an error state. Stop the session or rewind to continue.").into());
        }

        match name {
            AgentChatCommandName::Turn => self.decide_turn(runtime, &head, &session, body, command_id),
            AgentChatCommandName::Interrupt => self.decide_interrupt(runtime, body, command_id),
            AgentChatCommandName::Approval => self.decide_approval(runtime, body, command_id),
            AgentChatCommandName::Answer => self.decide_answer(runtime, &session, body, command_id).await,
            AgentChatCommandName::Dismiss => self.decide_dismiss(runtime, &session, body, command_id),
            AgentChatCommandName::Revert => self.decide_revert(runtime, body, command_id),
            AgentChatCommandName::Compact => match idle_compaction_of(body)? {
                None => self.decide_compaction(runtime, command_id, COMPACT_COMMAND_TEXT, None),
                Some(idle) => self.decide_idle_compaction(runtime, command_id, &idle.turn_id),
            },
            AgentChatCommandName::Background => self.decide_background(runtime, &head, &session, body, command_id),
            AgentChatCommandName::TaskStop => self.decide_task_stop(runtime, &head, &session, body, command_id),
            AgentChatCommandName::Mode => self.decide_mode(runtime, &head, &session, body, command_id),
            AgentChatCommandName::SessionStop => {
                let stopped = ThreadSessionState { status: ThreadSessionStatus::Stopped, active_turn_id: None, ..session };
                let (core, on) = (self.clone(), runtime.clone());
                Ok(Decision {
                    events: vec![self.build_event.build(&runtime.id, ThreadSessionSetPayload { session: stopped, turn: None, origin: rt::Origin::new() }, under(command_id, None))],
                    schedule: Some(Box::new(move || {
                        let (doer, stopping) = (core.clone(), on.clone());
                        core.run_stop_effect(&on, effect(move || async move { doer.stop_session_internal(&stopping).await })).detach();
                    })),
                    effect: None,
                })
            }
        }
    }

    fn decide_turn(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        session: &ThreadSessionState,
        body: &Map<String, Value>,
        command_id: &str,
    ) -> Result<Decision> {
        let is_true = |key: &str| body.get(key) == Some(&Value::Bool(true));
        let input = parse_turn_input(body.get("input"), false)?;
        let attachments = parse_attachments(body.get("attachments"), None)?;
        let context = parse_composer_context(body.get("context"))?;
        let interaction_mode = parse_interaction_mode(body.get("interactionMode"))?;
        // The agent exchange another chat's tool (or Orquester delivering a reply or merge) caused this turn in. The
        // daemon alone sets it (the remote transport strips it), so a value that does not parse is dropped, never a refusal.
        let caused_by = body.get("causedBy").and_then(parse_caused_by);
        // A redirect over pending approvals (`TurnCommandBody.declineApprovals`); parsed up front so a malformed list refuses before anything else is
        // decided.
        let decline_approvals = parse_decline_approvals(body.get("declineApprovals"))?;
        // A request may have opened since the daemon checked the head. Refuse before writing a receipt so the same command can retry. ifIdle always wins
        // when both are supplied.
        let allow_steer = is_true("ifReady") && !is_true("ifIdle");
        if (is_true("ifIdle") || allow_steer) && !self.thread_ready_for_delivery(runtime, allow_steer) {
            return Err(turn_not_idle_refusal().into());
        }
        let model_selection = match body.get("modelSelection") {
            None => None,
            selection => Some(parse_model_selection(selection, None)?),
        };
        if input.is_empty() && attachments.is_empty() {
            return Err(invalid_command("A turn needs input or at least one attachment.").into());
        }
        // Refuse BEFORE anything is committed. The adapter throws for the same text, but that happens in the turn effect, after the user's message is
        // on disk and rendered, which is the bug.
        if let Some(blocked) = blocked_provider_command_message(head.adapter, &input) {
            return Err(invalid_command(blocked).into());
        }
        // A compaction waits for the turn the card holds, so it can redirect nothing.
        if decline_approvals.is_some() && is_host_native_compact(&input, &attachments) {
            return Err(command_rejected(REDIRECT_COMPACT_REASON).into());
        }
        // The same host path as the `/compact` command, including its refusal and queueing rules.
        if is_host_native_compact(&input, &attachments) {
            return self.decide_compaction(runtime, command_id, &input, None);
        }
        // Where goals are the HOST's to parse (Codex), `/goal …` is a goal command and never reaches the model as text (T3 #13252). A malformed
        // one is refused here, before anything is committed.
        let host_parses_goals = self.adapter(head.adapter).is_some_and(|adapter| {
            let capabilities = adapter.capabilities();
            capabilities.goals.as_ref().is_some_and(|goals| goals.command == AdapterGoalCommand::Host)
        });
        if host_parses_goals && let Some(goal_command) = parse_host_goal_command(&input, &attachments) {
            let command = goal_command.map_err(invalid_command)?;
            return self.decide_goal_command(runtime, head, command_id, GoalRequest { input, command, context, model_selection });
        }

        // The approvals this message declines, in the order the fold holds them: every listed one still pending. One the user never saw refuses the whole
        // send: declining it on their behalf would answer a request they have not read.
        let declined = self.redirect_declines(runtime, decline_approvals.as_deref())?;
        // A subagent's approval takes the user's words as its denial, the only way they reach the agent that asked. When every declined approval is a
        // subagent's, the message goes there alone: nothing is steered into the main agent, and a denial carries no files.
        let feedback_to = self.subagent_feedback_requests(runtime, head, &declined);
        let feedback_only = !declined.is_empty() && feedback_to.len() == declined.len();
        if feedback_only && !attachments.is_empty() {
            return Err(command_rejected(SUBAGENT_FEEDBACK_ATTACHMENTS_REASON).into());
        }

        let message_id = self.ids.message_id("user:");
        let occurred_at = self.clock.now_iso();
        let mut events = Vec::new();
        // Each decline is the same `approval-response-requested` an answer on the card writes, under this command, ahead of the message it makes way for.
        for request_id in &declined {
            let decline = ThreadApprovalResponseRequestedPayload { request_id: request_id.clone(), decision: ApprovalDecision::Decline, origin: rt::Origin::new() };
            events.push(self.build_event.build(&runtime.id, decline, answering(command_id, Some(&occurred_at), request_id)));
        }
        if let Some(selection) = &model_selection
            && !model_selection_equals(Some(selection), Some(&head.model_selection))
        {
            let meta = ThreadMetaUpdatedPayload { model_selection: Some(selection.clone()), ..Default::default() };
            events.push(self.build_event.build(&runtime.id, meta, under(command_id, Some(&occurred_at))));
        }
        let message = ThreadMessageSentPayload {
            turn_id: session.active_turn_id.clone(),
            attachments: Some(attachments.clone()).filter(|attachments| !attachments.is_empty()),
            context,
            // A steer carries its own mode: every adapter applies it to the running turn (Claude/Grok switch the live session, Codex and OpenCode send it
            // with the steered prompt), so a default turn steered into plan now plans: `current_interaction_mode` reads it off this message. A new
            // turn's mode is on its `turn-start-requested` instead. A subagent's answer steers nothing, so it carries none.
            interaction_mode: (session.active_turn_id.is_some() && !feedback_only).then_some(interaction_mode),
            ..ThreadMessageSentPayload::new(message_id.clone(), ThreadMessageRole::User, input.clone())
        };
        events.push(self.build_event.build(&runtime.id, message, under(command_id, Some(&occurred_at))));
        // Steering: `send_turn` while a turn is active reuses the active turn id and injects into the running loop. It is neither an error nor a second turn,
        // so no pending turn row is opened for it. A subagent's answer is recorded as the user's message and starts nothing.
        if session.active_turn_id.is_none() && !feedback_only {
            let start = ThreadTurnStartRequestedPayload {
                model_selection: model_selection.clone(),
                // A steer joins the running turn and leaves its own exchange (no event here).
                caused_by,
                ..ThreadTurnStartRequestedPayload::new(None, message_id.clone(), interaction_mode)
            };
            events.push(self.build_event.build(&runtime.id, start, under(command_id, Some(&occurred_at))));
        }

        // The upload cap keyed on the mime the CLIENT declared at upload time, and the command bounds key on the size it declares here, so a 40 MiB file
        // uploaded as `application/octet-stream` could be sent as a 1 KB "image". The rule is that the bounds hold against the file the host STAT'd:
        // `send_turn_effect` re-checks it on EVERY path that sends, including a turn queued behind a compaction and a message-mode answer, which a check
        // here would miss.
        let queued_turn = QueuedTurn { message_id, input: input.clone(), attachments, interaction_mode, model_selection };
        let (core, runtime) = (self.clone(), runtime.clone());
        Ok(Decision {
            events,
            schedule: Some(Box::new(move || {
                // The declines go first, on the same effect queue: the provider is unblocked (and, where it takes one, told why) before the message reaches
                // it as a steer. A decline that fails writes its `respond.failed` row and the message is sent all the same.
                if !declined.is_empty() {
                    let (doer, on) = (core.clone(), runtime.clone());
                    let declining = effect(move || async move {
                        for request_id in declined {
                            let feedback = feedback_to.contains(&request_id).then(|| input.clone());
                            let options = ApprovalResponseOptions { redirect: Some(true), feedback };
                            doer.approval_effect(&on, request_id, ApprovalDecision::Decline, Some(options)).await?;
                        }
                        Ok(())
                    });
                    core.run_effect(&runtime, declining).detach();
                }
                if feedback_only {
                    return;
                }
                core.send_or_queue(&runtime, queued_turn);
            })),
            effect: None,
        })
    }

    /// A `/turn` that arrives during a compaction is queued per thread and replayed in order afterwards, each awaited before the next is dispatched and the
    /// original message id reused so the user sees one bubble, not two.
    fn send_or_queue(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn: QueuedTurn) {
        if self.compaction_in_the_way(runtime) {
            runtime.queued_turns.borrow_mut().push(turn);
            return;
        }
        let (core, on) = (self.clone(), runtime.clone());
        self.run_effect(runtime, effect(move || async move { core.send_turn_effect(&on, turn).await })).detach();
    }

    fn decide_interrupt(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, body: &Map<String, Value>, command_id: &str) -> Result<Decision> {
        let turn_id = parse_optional_turn_id(body.get("turnId"))?;
        // The daemon's stop cascade says why it interrupts a delegated chat (socket-trusted; the remote transport strips it): the timeline shows the chat
        // stopped because its parent did. A cause that does not parse is dropped, never a refusal.
        let cause = body.get("cause").and_then(parse_interrupt_cause);
        let occurred_at = self.clock.now_iso();
        // Host updates: a restart that lands while this Stop is under way does not undo it.
        let stopped_turn = turn_id.clone().or_else(|| self.current_session(runtime).active_turn_id);
        *runtime.user_interrupted_turn_id.borrow_mut() = stopped_turn;
        let request = ThreadTurnInterruptRequestedPayload { turn_id: turn_id.clone(), origin: rt::Origin::new() };
        let mut events = vec![self.build_event.build(&runtime.id, request, under(command_id, Some(&occurred_at)))];
        if let Some(cause) = cause {
            let summary = stop_cascaded_summary(cause.action, &cause.parent_title);
            let row = info_row(
                self.ids.event_id(),
                STOP_CASCADED_ACTIVITY_KIND,
                summary,
                rt::json::to_value(&cause),
                turn_id.as_deref(),
                &occurred_at,
            );
            events.push(self.build_event.build(&runtime.id, row, under(command_id, Some(&occurred_at))));
        }
        let housekeeping = body.get("cascade") == Some(&Value::Bool(false));
        let (core, on) = (self.clone(), runtime.clone());
        Ok(Decision {
            events,
            schedule: Some(Box::new(move || {
                // A Stop aimed at a turn that is over ends no compaction and cancels no message.
                let stale = turn_id.is_some() && turn_id != core.current_session(&on).active_turn_id;
                let (doer, interrupted) = (core.clone(), on.clone());
                let interrupt = effect(move || async move { doer.interrupt_effect(&interrupted, turn_id, housekeeping).await });
                if stale { core.run_effect(&on, interrupt) } else { core.run_stop_effect(&on, interrupt) }.detach();
            })),
            effect: None,
        })
    }

    fn decide_approval(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, body: &Map<String, Value>, command_id: &str) -> Result<Decision> {
        let request_id = parse_request_id(body)?;
        let decision = parse_approval_decision(body.get("decision"))?;
        // One answer per request: a second one (another tab, the MCP, a redirect that got there first) while the provider's resolution of the first is on
        // its way would answer it twice. A retry of the SAME command is its receipt's; this is a different command.
        if runtime.state.borrow().answered_approvals.as_ref().is_some_and(|answered| answered.contains_key(&request_id)) {
            return Err(command_rejected(APPROVAL_ALREADY_ANSWERED_REASON).into());
        }
        let response = ThreadApprovalResponseRequestedPayload { request_id: request_id.clone(), decision, origin: rt::Origin::new() };
        let (core, on) = (self.clone(), runtime.clone());
        Ok(Decision {
            events: vec![self.build_event.build(&runtime.id, response, answering(command_id, None, &request_id))],
            effect: Some(effect(move || async move { core.approval_effect(&on, request_id, decision, None).await })),
            schedule: None,
        })
    }

    async fn decide_answer(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        session: &ThreadSessionState,
        body: &Map<String, Value>,
        command_id: &str,
    ) -> Result<Decision> {
        let request_id = parse_request_id(body)?;
        // One answer per question, as for an approval: a second one (another tab, the MCP) while the provider's resolution of the first is on its way would
        // answer it twice. A retry of the SAME command is its receipt's.
        if runtime.state.borrow().answered_questions.as_ref().is_some_and(|answered| answered.contains_key(&request_id)) {
            return Err(command_rejected(QUESTION_ALREADY_ANSWERED_REASON).into());
        }
        let answers = parse_answers(body.get("answers"))?;
        let attachments_by_question_id: Option<AttachmentsByQuestionId> = parse_attachments_by_question_id(body.get("attachmentsByQuestionId"))?;
        // Persisted so an answered card renders without the original request.
        let question = runtime.state.borrow().pending.user_inputs.iter().find(|entry| entry.request_id == request_id).cloned();
        let mut question_text_by_id: IndexMap<String, String> = IndexMap::new();
        for entry in question.iter().flat_map(|question| &question.questions) {
            question_text_by_id.insert(entry.id.clone(), entry.question.clone());
        }
        // Every attachment must still resolve. An answer naming a file the host no longer has is refused HERE, before anything is committed, so the card
        // stays open instead of closing on an answer that can never reach the agent intact. The paths name each file in a message-mode echo.
        let attachments: Vec<AttachmentRef> = attachments_by_question_id.iter().flat_map(IndexMap::values).flatten().cloned().collect();
        let mut path_by_id: IndexMap<String, String> = IndexMap::new();
        for attachment in &attachments {
            let Ok(path) = self.store.resolve_attachment(&runtime.id, attachment.id()).await else {
                return Err(invalid_command(format!("Attachment '{}' is not available.", attachment.name())).into());
            };
            path_by_id.insert(attachment.id().to_owned(), path);
        }
        let response = ThreadUserInputResponseRequestedPayload {
            request_id: request_id.clone(),
            answers: answers.clone(),
            question_text_by_id: Some(question_text_by_id).filter(|texts| !texts.is_empty()),
            origin: rt::Origin::new(),
        };
        let response_requested = self.build_event.build(&runtime.id, response, answering(command_id, None, &request_id));
        // The second question path (Codex `delivery: "async"`, T3 `decider.ts:1629-1702`): the provider parked NO request, so there is nothing to reply to
        // over RPC: the answer IS an ordinary message, steered into the running turn (or starting one), and the card closes with the same deterministic
        // activity a dismissal writes.
        //
        // **Resolution and message are ONE command sequence.** The card must not be able to close without the message being committed, nor the message be
        // committed while the card stays open. Here that is one `events` list on one decision: every event below reaches `append` together or not at all,
        // with the steer as the decision's ONLY effect.
        let Some(question) = question.filter(|question| question.response_mode == Some(UserInputResponseMode::Message)) else {
            let (core, on) = (self.clone(), runtime.clone());
            return Ok(Decision {
                events: vec![response_requested],
                effect: Some(effect(move || async move { core.answer_effect(&on, request_id, answers, attachments_by_question_id).await })),
                schedule: None,
            });
        };
        let text = answer_message_text(&question.questions, &answers, attachments_by_question_id.as_ref(), &path_by_id);
        if text.is_empty() {
            return Err(invalid_command("An answer needs some text.").into());
        }
        let occurred_at = self.clock.now_iso();
        // Deterministic, like the activity's own id (T3 mints `async-answer:<requestId>` for both): a replayed command writes the same message id rather than
        // a duplicate.
        let message_id = format!("async-answer:{request_id}");
        let mut payload = json!({ "requestId": request_id, "responseMode": "message", "answers": answers });
        if let Some(by_question_id) = &attachments_by_question_id {
            payload["attachmentsByQuestionId"] = rt::json::to_value(by_question_id);
        }
        let resolved = info_row(
            format!("async-answer:{request_id}"),
            "user-input.resolved",
            "User input answered",
            payload,
            session.active_turn_id.as_deref(),
            &occurred_at,
        );
        let message = ThreadMessageSentPayload {
            turn_id: session.active_turn_id.clone(),
            attachments: Some(attachments.clone()).filter(|attachments| !attachments.is_empty()),
            ..ThreadMessageSentPayload::new(message_id.clone(), ThreadMessageRole::User, text.clone())
        };
        let mut events = vec![
            response_requested,
            self.build_event.build(&runtime.id, resolved, answering(command_id, Some(&occurred_at), &request_id)),
            self.build_event.build(&runtime.id, message, under(command_id, Some(&occurred_at))),
        ];
        // An answer has no mode of its own: it keeps the thread in the mode the log says it is in.
        let interaction_mode = {
            let state = runtime.state.borrow();
            current_interaction_mode(session.active_turn_id.as_deref(), &state.turns, &state.items)
        };
        if session.active_turn_id.is_none() {
            let start = ThreadTurnStartRequestedPayload::new(None, message_id.clone(), interaction_mode);
            events.push(self.build_event.build(&runtime.id, start, under(command_id, Some(&occurred_at))));
        }
        let queued_turn = QueuedTurn { message_id, input: text, attachments, interaction_mode, model_selection: None };
        let (core, runtime) = (self.clone(), runtime.clone());
        Ok(Decision { events, schedule: Some(Box::new(move || core.send_or_queue(&runtime, queued_turn))), effect: None })
    }

    fn decide_dismiss(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        session: &ThreadSessionState,
        body: &Map<String, Value>,
        command_id: &str,
    ) -> Result<Decision> {
        let request_id = parse_request_id(body)?;
        let response_mode = {
            let state = runtime.state.borrow();
            state.pending.user_inputs.iter().find(|entry| entry.request_id == request_id).map(|question| question.response_mode)
        };
        let Some(response_mode) = response_mode else {
            return Err(command_rejected("This question has already been answered.").into());
        };
        // Dismiss is legal ONLY for a message-mode question (T3 `decider.ts:1769-1775`): a native callback leaves the provider blocked until it gets a reply,
        // so it still needs an answer or an interrupted turn.
        if response_mode != Some(UserInputResponseMode::Message) {
            return Err(command_rejected("This question needs an answer. Answer it or stop the turn.").into());
        }
        let created_at = self.clock.now_iso();
        let row = info_row(
            // The deterministic id.
            format!("async-dismiss:{request_id}"),
            "user-input.resolved",
            "User input dismissed",
            json!({ "requestId": request_id, "responseMode": "message" }),
            session.active_turn_id.as_deref(),
            &created_at,
        );
        // The agent is not messaged.
        let events = vec![self.build_event.build(&runtime.id, row, answering(command_id, Some(&created_at), &request_id))];
        Ok(Decision { events, ..Default::default() })
    }

    fn decide_revert(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, body: &Map<String, Value>, command_id: &str) -> Result<Decision> {
        let target_turn_count = parse_target_turn_count(body.get("targetTurnCount"))?;
        // Turns count by ORDER, never by the checkpoint list, which a non-git project, a failed capture or a resumed history leaves sparse.
        let current = started_turns(&runtime.state.borrow().turns).len() as i64;
        if target_turn_count > current {
            return Err(command_rejected(format!(
                "Cannot rewind to turn {target_turn_count}: this thread has {current} turn{}.",
                if current == 1 { "" } else { "s" }
            ))
            .into());
        }
        if self.turn_is_active(runtime) {
            return Err(command_rejected("Stop the current turn before rewinding this thread.").into());
        }
        let (core, on) = (self.clone(), runtime.clone());
        Ok(Decision {
            events: vec![self.build_event.build(&runtime.id, ThreadCheckpointRevertRequestedPayload { target_turn_count, origin: rt::Origin::new() }, under(command_id, None))],
            effect: Some(effect(move || async move { core.revert_effect(&on, target_turn_count).await })),
            schedule: None,
        })
    }

    /// The user's Ctrl+B. Refused, not ignored, where the provider cannot do it: the button is gated on the same capability, so a refusal here means
    /// a stale client, and it should hear so.
    fn decide_background(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        session: &ThreadSessionState,
        body: &Map<String, Value>,
        command_id: &str,
    ) -> Result<Decision> {
        let adapter = self.adapter(head.adapter);
        let Some(adapter) = adapter.filter(|adapter| adapter.methods().background_tasks && adapter.capabilities().supports_background_tasks == Some(true)) else {
            return Err(command_rejected(format!("{} cannot move a running command to the background.", head.adapter)).into());
        };
        if session.active_turn_id.is_none() {
            return Err(command_rejected("Nothing is running.").into());
        }
        let tool_use_id = body.get("toolUseId").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_owned);
        let created_at = self.clock.now_iso();
        let row = info_row(
            format!("background:{command_id}"),
            "background.requested",
            if tool_use_id.is_some() { "Moved the command to the background" } else { "Moved running work to the background" },
            tool_use_id.as_ref().map_or_else(|| json!({}), |tool_use_id| json!({ "toolUseId": tool_use_id })),
            session.active_turn_id.as_deref(),
            &created_at,
        );
        let events = vec![self.build_event.build(&runtime.id, row, under(command_id, Some(&created_at)))];
        let (core, on) = (self.clone(), runtime.clone());
        let moving = effect(move || async move {
            let failed = |summary: &str, detail: String| {
                let row = ActivityInput {
                    kind: "provider.background.failed".to_owned(),
                    summary: summary.to_owned(),
                    detail: Some(detail),
                    ..Default::default()
                };
                core.append_activity(&on, row)
            };
            if !adapter.has_session(&on.id) {
                let detail = "No active provider session is bound to this thread.".to_owned();
                return failed("Could not move the command to the background", detail).await;
            }
            let moved = match adapter.background_tasks(&on.id, tool_use_id.as_deref()).await {
                Ok(false) => failed("Nothing to move to the background", "The command had already finished.".to_owned()).await,
                Ok(true) => Ok(()),
                Err(error) => Err(error),
            };
            match moved {
                Ok(()) => Ok(()),
                Err(error) => failed("Could not move the command to the background", describe_failure(&error)).await,
            }
        });
        Ok(Decision { events, effect: Some(moving), schedule: None })
    }

    /// One live task (a workflow run, a subagent, a shell) stopped while the turn and every other task keep running. Refused, not ignored, where the
    /// provider cannot do it (the Stop is gated on the same capability, so a refusal means a stale client or an MCP caller), and for any row
    /// `task_stop_refusal` rules out, a workflow's member among them, which the provider cannot stop on its own.
    fn decide_task_stop(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        session: &ThreadSessionState,
        body: &Map<String, Value>,
        command_id: &str,
    ) -> Result<Decision> {
        let adapter = self.adapter(head.adapter);
        let Some(adapter) = adapter.filter(|adapter| adapter.methods().stop_task && adapter.capabilities().supports_task_stop == Some(true)) else {
            return Err(command_rejected(format!("{} cannot stop a single background task. Use Stop to end all of them.", head.adapter)).into());
        };
        let task_id = parse_task_id(body.get("taskId"))?;
        let roster = runtime.state.borrow().roster.clone();
        if let Some(refusal) = task_stop_refusal(&roster, &task_id) {
            return Err(command_rejected(refusal).into());
        }
        let title = roster.iter().find(|agent| agent.id == task_id).map_or_else(|| task_id.clone(), |agent| agent.title.clone());
        let created_at = self.clock.now_iso();
        // Not `taskId`: a row carrying one joins that task's rows in the timeline, and this is the user's request, not the task's.
        let payload = json!({ "targetTaskId": task_id });
        let row = info_row(
            format!("task-stop:{command_id}"),
            TASK_STOP_REQUESTED_ACTIVITY_KIND,
            format!("Stopping {title}"),
            payload.clone(),
            session.active_turn_id.as_deref(),
            &created_at,
        );
        let events = vec![self.build_event.build(&runtime.id, row, under(command_id, Some(&created_at)))];
        let (core, on) = (self.clone(), runtime.clone());
        let stopping = effect(move || async move {
            let failed = |detail: String| {
                let row = ActivityInput {
                    kind: TASK_STOP_FAILED_ACTIVITY_KIND.to_owned(),
                    summary: format!("Could not stop {title}"),
                    detail: Some(detail),
                    payload: payload.as_object().cloned(),
                    ..Default::default()
                };
                core.append_activity(&on, row)
            };
            if !adapter.has_session(&on.id) {
                return failed("No active provider session is bound to this thread.".to_owned()).await;
            }
            match adapter.stop_task(&on.id, &task_id).await {
                Ok(()) => Ok(()),
                Err(error) => failed(describe_failure(&error)).await,
            }
        });
        Ok(Decision { events, effect: Some(stopping), schedule: None })
    }

    fn decide_mode(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &Rc<ThreadHead>,
        session: &ThreadSessionState,
        body: &Map<String, Value>,
        command_id: &str,
    ) -> Result<Decision> {
        let runtime_mode = match body.get("runtimeMode") {
            None => None,
            mode => Some(parse_runtime_mode(mode, None)?),
        };
        let model_selection = match body.get("modelSelection") {
            None => None,
            selection => Some(parse_model_selection(selection, None)?),
        };
        if runtime_mode.is_none() && model_selection.is_none() {
            return Err(invalid_command("mode requires runtimeMode or modelSelection.").into());
        }
        let mut events = Vec::new();
        let occurred_at = self.clock.now_iso();
        // A live session restarts for either change, which never happens while the thread is busy (`restart_blocker`). A model change waits for the idle
        // point; a permission change is refused instead, so a running agent never keeps permissions the user just took away.
        let mode_adapter = self.adapter(head.adapter).filter(|adapter| adapter.has_session(&runtime.id));
        let busy = mode_adapter.and_then(|adapter| self.restart_blocker(runtime, head, Some(&adapter)));
        let changed_mode = runtime_mode.filter(|mode| *mode != head.runtime_mode);
        if let (Some(busy), Some(_)) = (busy, changed_mode) {
            return Err(command_rejected(match busy {
                RestartBlocker::Turn => "Wait for the agent to finish the current turn before changing the permission mode.",
                RestartBlocker::Request => "Answer the agent's open request before changing the permission mode.",
                RestartBlocker::Background => "Wait for the background work to finish before changing the permission mode.",
                RestartBlocker::Goal => "Pause the goal before changing the permission mode.",
            })
            .into());
        }
        if let Some(runtime_mode) = changed_mode {
            events.push(self.build_event.build(&runtime.id, ThreadRuntimeModeSetPayload { runtime_mode, origin: rt::Origin::new() }, under(command_id, Some(&occurred_at))));
        }
        if let Some(selection) = &model_selection
            && !model_selection_equals(Some(selection), Some(&head.model_selection))
        {
            let meta = ThreadMetaUpdatedPayload { model_selection: Some(selection.clone()), ..Default::default() };
            events.push(self.build_event.build(&runtime.id, meta, under(command_id, Some(&occurred_at))));
            if busy.is_some() {
                let row = info_row(
                    format!("mode-deferred:{command_id}"),
                    "provider.session.restart.deferred",
                    "The new model settings apply once the agent is idle",
                    json!({}),
                    session.active_turn_id.as_deref(),
                    &occurred_at,
                );
                events.push(self.build_event.build(&runtime.id, row, under(command_id, Some(&occurred_at))));
            }
        }
        if events.is_empty() {
            // Nothing changed: still a receipt, still `{seq}`, no provider work.
            let meta = ThreadMetaUpdatedPayload { model_selection, ..Default::default() };
            events.push(self.build_event.build(&runtime.id, meta, under(command_id, Some(&occurred_at))));
            return Ok(Decision { events, ..Default::default() });
        }
        let (core, on, adapter_id) = (self.clone(), runtime.clone(), head.adapter);
        let restarting = effect(move || async move {
            // The ensure step is the only thing that restarts a session, and it is a no-op when nothing changed. A thread with no live session is left
            // alone: the next `/turn` starts it with the new mode rather than spending a provider child on a setting change.
            if !core.adapter(adapter_id).is_some_and(|adapter| adapter.has_session(&on.id)) {
                return Ok(());
            }
            let Err(error) = core.ensure_session(&on, EnsureSessionOptions::default()).await else { return Ok(()) };
            let detail = describe_failure(&error);
            let row = ActivityInput {
                kind: "provider.turn.start.failed".to_owned(),
                summary: "Provider session restart failed".to_owned(),
                detail: Some(detail.clone()),
                ..Default::default()
            };
            core.append_activity(&on, row).await?;
            let failed = core.current_session(&on).failed(detail);
            core.persist_session(&on, failed, PersistSessionOptions::default()).await
        });
        Ok(Decision { events, effect: Some(restarting), schedule: None })
    }

    /// Receipt first, decide, commit with the receipt, then the decision's `schedule` or `effect`.
    pub(crate) fn command(
        self: &Rc<Self>,
        thread_id: &str,
        name: AgentChatCommandName,
        body: Value,
    ) -> Promise<Result<CommandReceiptResponse>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            let queue = runtime.commands.clone();
            queue.run(move || async move { core.command_now(&runtime, &thread_id, name, body).await }).await
        })
    }

    async fn command_now(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        thread_id: &str,
        name: AgentChatCommandName,
        body: Value,
    ) -> Result<CommandReceiptResponse> {
        let body = require_body(body);
        let command_id = require_command_id(&body)?;

        // Receipt first: a receipt only proves that exact command was handled.
        if let Some(seq) = self.recorded_answer(thread_id, &command_id).await? {
            return Ok(CommandReceiptResponse { seq });
        }

        let decision = match self.decide(runtime, name, &body, &command_id).await {
            Ok(decision) => decision,
            Err(error) => {
                self.record_rejection(runtime, &command_id, &error).await;
                return Err(error);
            }
        };

        let receipt = CommitReceipt { command_id, status: CommandReceiptStatus::Accepted, error: None };
        let result = self.commit(runtime, decision.events, Some(receipt)).await?;
        // Strictly after the receipt: `/turn` answers as soon as the command is recorded, and a provider refusal becomes a timeline row.
        if let Some(schedule) = decision.schedule {
            schedule();
        } else if let Some(effect) = decision.effect {
            self.run_effect(runtime, effect).detach();
        }
        Ok(CommandReceiptResponse { seq: result.seq })
    }

    /// The receipt a command id already has; `COMMAND_ID_CONFLICT` when it is another thread's.
    pub(crate) async fn receipt_of(self: &Rc<Self>, thread_id: &str, command_id: &str) -> Result<Option<CommandReceipt>> {
        let Some(receipt) = self.store.get_receipt(command_id).await? else { return Ok(None) };
        if receipt.thread_id != thread_id {
            let conflict = format!("commandId '{command_id}' is already recorded against another thread.");
            return Err(AgentChatCommandError::new(AgentChatErrorCode::CommandIdConflict, conflict)
                .with_detail(json!({ "threadId": receipt.thread_id }))
                .into());
        }
        Ok(Some(receipt))
    }

    /// The receipt a command id already has, as [`Self::command`] and `set_identity` answer it: its `seq`, its recorded rejection replayed, or
    /// `COMMAND_ID_CONFLICT` when it is another thread's. `None`: a new command.
    pub(crate) async fn recorded_answer(self: &Rc<Self>, thread_id: &str, command_id: &str) -> Result<Option<i64>> {
        let Some(receipt) = self.receipt_of(thread_id, command_id).await? else { return Ok(None) };
        if receipt.status == CommandReceiptStatus::Accepted {
            return Ok(Some(receipt.seq));
        }
        Err(match receipt.error {
            Some(error) => replay_recorded_rejection(&error.code, &error.message, error.detail),
            None => replay_recorded_rejection("COMMAND_REJECTED", "Previously rejected.", None),
        }
        .into())
    }

    /// Records a rejection the client may be answered again with. Nothing for an error that is not a recorded `AgentChatCommandError`; a failed write is
    /// logged.
    pub(crate) async fn record_rejection(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, command_id: &str, error: &Error) {
        let Some(refusal) = error.downcast_ref::<AgentChatCommandError>().filter(|refusal| refusal.recorded()) else { return };
        let receipt = CommandReceipt {
            command_id: command_id.to_owned(),
            thread_id: runtime.id.clone(),
            seq: runtime.state.borrow().seq,
            status: CommandReceiptStatus::Rejected,
            accepted_at: self.clock.now_iso(),
            error: Some(CommandReceiptError {
                code: refusal.code.as_str().to_owned(),
                message: refusal.message.clone(),
                detail: refusal.detail.clone(),
                origin: rt::Origin::new(),
            }),
            origin: rt::Origin::new(),
        };
        if let Err(write_error) = self.store.put_receipt(receipt).await {
            self.logger.warn("agent-host: failed to record a rejected receipt", Some((&write_error).into()));
        }
    }
}

/// A question's answers that answer nothing: none at all, or an empty record.
pub(crate) fn is_unanswered(answers: Option<&Value>) -> bool {
    match answers {
        None | Some(Value::Null) => true,
        Some(Value::Object(answers)) => answers.is_empty(),
        Some(_) => false,
    }
}

/// True while nothing has implemented the thread's LATEST proposed plan, not "a plan was ever proposed": without the second half the flag is
/// sticky for as long as that one row survives retention, so every surface reading it shows a permanent "Plan Ready" and the ranking puts it above
/// Monitoring forever.
pub(crate) fn has_actionable_proposed_plan(runtime: &ThreadRuntime) -> bool {
    let state = runtime.state.borrow();
    let is_plan = |item: &ThreadItem| item.as_activity().is_some_and(|activity| activity.activity_kind == "turn.proposed.completed");
    let Some(latest_plan_index) = state.items.iter().rposition(is_plan) else { return false };
    let mut later = state.items[latest_plan_index + 1..].iter().filter_map(ThreadItem::as_message);
    !later.any(|message| message.role == ThreadMessageRole::User && is_plan_implementation_message(&message.text))
}

/// TS's `TurnNotIdleRefusal`: the `/turn` delivery precondition (`ifIdle` or `ifReady`) was refused. 409 `TURN_NOT_IDLE`, which is not a recorded
/// rejection code: a refusal of the moment, the same command id may land later.
pub(crate) fn turn_not_idle_refusal() -> AgentChatCommandError {
    idle_compaction_refusal("The thread cannot take this message yet.")
}

/// TS's `IdleCompactionRefusal`: an idle compaction's precondition (`CompactCommandBody.idle`) refused. 409 `TURN_NOT_IDLE`, never recorded as a receipt:
/// the same fixed id `idle-compact:<chat>:<turn>` may come again inside the window once the chat is idle (the daemon's scheduler re-posts it), and a
/// recorded refusal would replay to that retry and lose the turn's compaction.
pub(crate) fn idle_compaction_refusal(message: impl Into<String>) -> AgentChatCommandError {
    AgentChatCommandError::new(AgentChatErrorCode::TurnNotIdle, message)
}
