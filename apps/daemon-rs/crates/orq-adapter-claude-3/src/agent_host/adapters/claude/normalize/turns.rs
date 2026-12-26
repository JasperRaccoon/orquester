//! `normalize.ts` 904–1306 and 4838–4876: turns, the message held for the next one, and the session's end.
use super::events::{EventExtra, sdk_raw, tool_item_payload};
use super::state::{ClaudeTurnState, MAX_OWNER_DEPTH, RateLimitState, ToolInFlight};
use super::tasks::{BACKGROUND_SHELL_STOPPED_DETAIL, ShellItemEnd};
use super::{BackgroundShellChange, ClaudeNormalizer, ClaudeTurnBoundary};
use claude_sdk::SDKMessage;
use orq_adapter_claude_1::agent_host::adapters::claude::usage::{
    NormalizeTurnTokenUsageInput, claude_total_processed_tokens, max_context_window_from_model_usage, normalize_turn_token_usage,
    total_processed_from_model_usage,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ProviderThreadTurnSnapshot, RuntimeEvent, RuntimeEventBody, RuntimeEventRaw, RuntimeItemStatus, RuntimeSessionState,
    RuntimeTaskCompletedStatus, RuntimeTurnState, TaskCompletedPayload, TurnCompletedPayload, TurnStartedPayload,
};
use rt::json::{self, Value};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// What [`ClaudeNormalizer::begin_turn`] opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeTurnStart {
    pub turn_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub synthetic: bool,
    /// The transcript uuid the turn starts at. `None`: the turn id itself.
    pub anchor_uuid: Option<String>,
}

/// The text field each mergeable delta kind carries.
fn mergeable_delta_field(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "text_delta" => "text",
        "thinking_delta" => "thinking",
        "input_json_delta" => "partial_json",
        _ => return None,
    })
}

/// Join `next` onto `previous` when both are consecutive deltas of the same block and kind; false when they cannot merge. Replaying the merged
/// frame emits exactly what the two would have, joined (see `pre_turn_stream`).
fn merge_delta_frames(previous: &mut SDKMessage, next: &SDKMessage) -> bool {
    let mergeable = |previous: &Value| {
        let (before, after) = (previous.get("event")?, next.event()?);
        let is_delta = |event: &Value| json::get_str(event, &["type"]) == Some("content_block_delta");
        if !is_delta(before) || !is_delta(after) || before.get("index") != after.get("index") {
            return None;
        }
        let (head, tail) = (before.get("delta")?, after.get("delta")?);
        let kind = head.get("type").filter(|kind| Some(*kind) == tail.get("type"))?;
        let field = mergeable_delta_field(kind.as_str()?)?;
        head.get(field)?.as_str()?;
        Some((field, tail.get(field)?.as_str()?))
    };
    let Some((field, tail)) = mergeable(previous.as_value()) else {
        return false;
    };
    // In place: a held block of thousands of deltas is one growing string, copied once (while the caller still holds its first frame).
    let mut merged = std::mem::take(previous).into_value();
    if let Some(Value::String(text)) = merged.pointer_mut(&format!("/event/delta/{field}")) {
        text.push_str(tail);
    }
    *previous = merged.into();
    true
}

impl ClaudeNormalizer {
    /// Open a turn: a synthetic turn still open is settled first, and the message held for it is replayed into it.
    pub fn begin_turn(&self, input: ClaudeTurnStart) -> Vec<RuntimeEvent> {
        // A synthetic turn still open is settled first, exactly as `send_turn` settles one it finds at entry: the CLI can open one DURING
        // `send_turn`'s own awaits. Overwritten, it never settled and its open items never closed.
        let mut events = if self.turn_state().is_some_and(|turn| turn.synthetic) {
            self.complete_turn(RuntimeTurnState::Completed, None, None)
        } else {
            Vec::new()
        };
        let started_at = self.clock.now_iso();
        // A window rejected while no turn was open is still rejected: a failed result of this turn names it.
        let between = self.between_turns_rate_limits.take();
        let rate_limits = RateLimitState { announced_keys: Default::default(), ..between };
        *self.turn_state.borrow_mut() = Some(Rc::new(ClaudeTurnState {
            turn_id: input.turn_id.clone(),
            started_at,
            synthetic: input.synthetic,
            rate_limits: RefCell::new(rate_limits),
            ..Default::default()
        }));
        self.wake_signalled.set(false);
        // A turn that opens takes no call already in flight. A woken parent streams before the complete frame that opens its synthetic turn,
        // but that message is HELD and replayed below, so its calls start on the turn that opens. A call the tail of an older message streamed
        // after its turn ended is that message's turn's (`handle_content_block_start`); a subagent's call is its own and never joins a parent
        // turn.
        let anchor_uuid = input.anchor_uuid.unwrap_or_else(|| input.turn_id.clone());
        self.turn_start_message_ids.borrow_mut().push(Some(anchor_uuid.clone()));
        self.turn_boundaries.borrow_mut().push(ClaudeTurnBoundary { turn_id: input.turn_id.clone(), uuid: Some(anchor_uuid) });
        events.push(RuntimeEvent::new(
            self.base(EventExtra { turn_id: Some(input.turn_id), ..Default::default() }),
            RuntimeEventBody::TurnStarted(TurnStartedPayload { model: input.model, effort: input.effort }),
        ));
        events.extend(self.session_state_changed(RuntimeSessionState::Running, Some("turn:started"), None));
        events.extend(self.replay_pre_turn_stream());
        events
    }

    /// Hold a parent stream frame that arrived with no turn open (see `pre_turn_stream`). Only a message whose `message_start` was itself held
    /// is kept: the tail of a stream that began inside a turn, an interrupt's leftovers, is processed as usual. Returns whether it was held.
    pub(super) fn hold_pre_turn_frame(&self, message: &SDKMessage) -> bool {
        let kind = message.event().and_then(|event| json::get_str(event, &["type"]));
        if kind == Some("message_start") {
            *self.pre_turn_stream.borrow_mut() = Some(vec![message.clone()]);
            // No turn yet: its replay's `message_start` names the one it opens.
            *self.stream_message_turn_id.borrow_mut() = None;
            self.stream_run_ended.set(false);
            return true;
        }
        let mut pre_turn_stream = self.pre_turn_stream.borrow_mut();
        let Some(frames) = pre_turn_stream.as_mut() else {
            return false;
        };
        if kind == Some("message_stop") {
            // A message that ended with no turn claiming it has no turn to join.
            *pre_turn_stream = None;
            return false;
        }
        // Consecutive deltas of one block ride one frame, so a held message grows with its content (which the model's output limit bounds) and
        // never with its frame count: a long first thinking block is thousands of them.
        if !frames.last_mut().is_some_and(|last| merge_delta_frames(last, message)) {
            frames.push(message.clone());
        }
        true
    }

    /// The CLI started answering by itself: the session is working from this `message_start` on, though the turn it opens only exists once the
    /// message's first block is complete. Said at once, as `session.state.changed {running}` with no turn.
    pub(super) fn wake_started(&self) -> Vec<RuntimeEvent> {
        let events = self.session_state_changed(RuntimeSessionState::Running, Some("wake:streaming"), None);
        if !events.is_empty() {
            self.wake_signalled.set(true);
        }
        events
    }

    /// The held message ended with no turn opening: back to `ready`, when the wake said `running`.
    pub(super) fn wake_dropped(&self) -> Vec<RuntimeEvent> {
        if !self.wake_signalled.get() || self.turn_state.borrow().is_some() {
            return Vec::new();
        }
        self.wake_signalled.set(false);
        self.session_state_changed(RuntimeSessionState::Ready, Some("wake:dropped"), None)
    }

    /// Feed the held message into the turn that just opened (see `pre_turn_stream`).
    pub(super) fn replay_pre_turn_stream(&self) -> Vec<RuntimeEvent> {
        let held = self.pre_turn_stream.take().unwrap_or_default();
        held.iter().flat_map(|frame| self.handle_stream_event(frame)).collect()
    }

    /// Settle the in-flight turn. Every open tool item and assistant text block is closed first, so a running state never outlives its turn
    /// (§4.1). `result` is the CLI's `result` message, when one ended it.
    pub fn complete_turn(&self, status: RuntimeTurnState, error_message: Option<&str>, result: Option<&SDKMessage>) -> Vec<RuntimeEvent> {
        // A turn that ends is the end of the wait: no summary is coming.
        let mut events = self.release_pending_compaction(None);
        let read = |key: &str| result.and_then(|result| result.get(key));

        // `modelUsage[*].contextWindow` is the model's NOMINAL window, and the max across models at that: on a 1M model under a smaller
        // compaction policy it is not what the CLI measures its own percentage against. Once `getContextUsage` has named `rawMaxTokens`, that
        // stays the denominator; this remains the only source before the first answer, and on a CLI that has none.
        let result_context_window = max_context_window_from_model_usage(read("modelUsage"));
        if result_context_window.is_some() && !self.context_window_is_authoritative.get() {
            self.last_known_context_window.set(result_context_window);
        }
        // §7.6's "total processed across the thread": `modelUsage` is cumulative across turns and counts subagents and compaction, while
        // `result.usage` is the per-turn main-loop rollup, only the fallback for a result that carries no `modelUsage` at all.
        let accumulated_total =
            total_processed_from_model_usage(read("modelUsage")).or_else(|| claude_total_processed_tokens(read("usage")));
        if accumulated_total.is_some() {
            self.last_known_total_processed_tokens.set(accumulated_total);
        }
        let usage_snapshot = self.turn_usage_snapshot();
        let payload = result.map_or_else(|| json!({ "status": status }), |result| result.as_value().clone());

        let Some(turn) = self.turn_state() else {
            // A result with no local turn is never a turn this adapter started: what lands here is the resume handshake (`system/init` +
            // `result` with `num_turns: 0`), a late result for a turn already closed locally, or a stream failure with no turn in flight. Keep
            // the usage emission, drop the lifecycle event: an untargeted `turn.completed` carries no turnId and the projection would flip a
            // turn that never existed (§4.5). A message still held for a turn that never opened ends with it.
            *self.pre_turn_stream.borrow_mut() = None;
            events.extend(self.wake_dropped());
            events.extend(self.emit_thread_token_usage(usage_snapshot, "claude/result", &payload, self.active_turn_id()));
            return events;
        };

        let item_status = match status {
            RuntimeTurnState::Completed => RuntimeItemStatus::Completed,
            _ => RuntimeItemStatus::Failed,
        };
        for (index, tool) in self.open_tools() {
            // A BACKGROUND agent works on after the parent's turn ends (the CLI's default since 2.1.280), so its calls are not this turn's to
            // settle: force-completing one reported it "completed" with no result, and dropped the real one when it arrived (fixtures README
            // observation 22). It closes by its own tool_result, on its owner's terminal edge (`close_in_flight_tools_of`) or with the session
            // (`close_live_tasks`).
            if self.outlives_parent_turn(&tool) {
                continue;
            }
            events.push(self.forced_tool_completion(&tool, item_status, sdk_raw("claude/result", payload.clone())));
            self.in_flight_tools.borrow_mut().shift_remove(&index);
        }

        let blocks = turn.assistant_text_block_order.borrow().clone();
        for block in &blocks {
            events.extend(self.complete_assistant_text_block(block, true, "claude/result", &payload));
        }

        let items = turn.items.borrow().clone();
        self.turns.borrow_mut().push(ProviderThreadTurnSnapshot { id: turn.turn_id.clone(), items });

        events.extend(self.emit_thread_token_usage(usage_snapshot, "claude/result", &payload, self.active_turn_id()));

        let token_usage = normalize_turn_token_usage(NormalizeTurnTokenUsageInput {
            usage: read("usage"),
            result_subtype: result.and_then(|result| result.subtype()),
            has_subagents: turn.has_subagents.get(),
            terminal_status: status,
        });
        events.push(RuntimeEvent::new(
            self.base(EventExtra { turn_id: Some(turn.turn_id.clone()), ..Default::default() }),
            RuntimeEventBody::TurnCompleted(TurnCompletedPayload {
                state: status,
                stop_reason: read("stop_reason").map(|reason| reason.as_str().map(str::to_owned)),
                token_usage: Some(token_usage),
                total_cost_usd: read("total_cost_usd").and_then(json::num),
                error_message: error_message.map(str::to_owned),
            }),
        ));

        *self.turn_state.borrow_mut() = None;
        events.extend(self.session_state_changed(RuntimeSessionState::Ready, Some("turn:settled"), None));
        events
    }

    /// The calls in flight, as they are now.
    fn open_tools(&self) -> Vec<(i64, Rc<ToolInFlight>)> {
        self.in_flight_tools.borrow().iter().map(|(index, tool)| (*index, tool.clone())).collect()
    }

    /// Every live task closed `stopped`, for a session that is going away (§3.1).
    pub fn close_live_tasks(&self) -> Vec<RuntimeEvent> {
        // Frames of a subagent that was never named have nowhere to go once the turn is over; they must not outlive it. Nor may a parent
        // message still waiting for its turn, or the join of a stream that is going away.
        self.drop_pending_nested();
        *self.pre_turn_stream.borrow_mut() = None;
        // The session is going away: its exit is the state that follows.
        self.wake_signalled.set(false);
        *self.stream_message_id.borrow_mut() = None;
        self.streamed_blocks.borrow_mut().clear();
        self.snapshot_block_cursor.borrow_mut().clear();
        // A session that is going away is not compacting either, and a boundary still waiting for its summary must be released, never dropped.
        self.compacting.set(false);
        let mut events = self.release_pending_compaction(None);
        let closed = !self.live_task_ids.borrow().is_empty();
        let raw = sdk_raw("claude/session/closed", json!({ "reason": "session closed" }));
        // Every call a subagent still has open dies with the session, ahead of its task's row. A background agent's calls outlive the parent's
        // turn, and teardown runs this BEFORE `complete_turn` (with no turn to complete at all between parent turns), so this is the one place
        // sure to settle them (§3.1). The parent's own calls stay `complete_turn`'s.
        for (index, tool) in self.open_tools() {
            if tool.agent_id.is_none() {
                continue;
            }
            events.push(self.forced_tool_completion(&tool, RuntimeItemStatus::Failed, raw.clone()));
            self.in_flight_tools.borrow_mut().shift_remove(&index);
        }
        // A workflow's agents die with it: theirs first, as on its real end.
        let coordinators: Vec<String> = self.workflow_runs.borrow().keys().cloned().collect();
        for coordinator_task_id in &coordinators {
            events.extend(self.settle_workflow_members(coordinator_task_id, RuntimeTaskCompletedStatus::Stopped, &raw));
        }
        for task_id in self.live_tasks() {
            self.live_task_ids.borrow_mut().shift_remove(&task_id);
            if self.task_agents.borrow().contains_key(&task_id) {
                // A running state never outlives its process (§3.1): the shell's own item is closed first, exactly as on a real notification.
                events.extend(self.close_stopped_shell(&task_id, &raw));
            }
            let linkage = self.task_linkage_for(&task_id);
            events.push(RuntimeEvent::new(
                self.active_base(None),
                RuntimeEventBody::TaskCompleted(TaskCompletedPayload {
                    linkage,
                    ..TaskCompletedPayload::new(task_id, RuntimeTaskCompletedStatus::Stopped)
                }),
            ));
        }
        // A shell whose task already left the liveness set (the level signal clears it early) may still have an open item; nothing else will
        // close it.
        let open_shells: Vec<String> = {
            let task_agents = self.task_agents.borrow();
            task_agents.values().filter(|agent| agent.shell_item_open).map(|agent| agent.task_id.clone()).collect()
        };
        for task_id in &open_shells {
            events.extend(self.close_stopped_shell(task_id, &raw));
        }
        if closed && let Some(on_live_tasks_changed) = &self.options.on_live_tasks_changed {
            on_live_tasks_changed(&self.live_tasks());
        }
        events
    }

    /// The row of a shell its session stopped, closed `failed`, and its tail's end.
    fn close_stopped_shell(&self, task_id: &str, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
        let events = self.close_background_shell_item(
            task_id,
            ShellItemEnd {
                status: RuntimeItemStatus::Failed,
                detail: Some(BACKGROUND_SHELL_STOPPED_DETAIL),
                exit_code: None,
                raw: raw.clone(),
            },
        );
        if let Some(on_background_shell) = &self.options.on_background_shell {
            on_background_shell(BackgroundShellChange::Stop { task_id: task_id.to_owned() });
        }
        events
    }

    /// Whether a surfaced task's work still runs, as this CLI process accounts for it: live from its start until its terminal edge, the
    /// session's end, or, for background work, its absence from the CLI's own live set (`background_tasks_changed`, fixtures README
    /// observation 18b). `None` for a task this process never named.
    pub fn background_task_live(&self, task_id: &str) -> Option<bool> {
        if self.live_task_ids.borrow().contains(task_id) {
            return Some(true);
        }
        self.task_agents.borrow().contains_key(task_id).then_some(false)
    }

    /// Whether a user's stop of this task can leave the CLI's `stoppedByUser` mark on a subagent (spec 2026-11-14 §2): a subagent
    /// (`local_agent`), or a task this process never typed. A shell's or monitor's mark means nothing, and a workflow's agents are not
    /// resumed one by one.
    pub fn stop_may_mark_subagent(&self, task_id: &str) -> bool {
        let task_agents = self.task_agents.borrow();
        let task_type = task_agents.get(task_id).and_then(|agent| agent.task_type.as_deref());
        task_type.is_none_or(|task_type| task_type == "local_agent")
    }

    /// True for a call of background work: its owner, or an agent that owner runs inside, is a live task the CLI runs in the background. A
    /// foreground agent the parent is waiting on ends inside the parent's turn and keeps its turn end; one nested in a background agent works
    /// on with it.
    pub(super) fn outlives_parent_turn(&self, tool: &ToolInFlight) -> bool {
        // A workflow agent's call (read from its transcript) belongs to the run, which runs in the background whatever the parent's turns do.
        if let Some(member) = tool.agent_id.as_deref().and_then(|agent_id| self.workflow_member_of(agent_id)) {
            return !member.run.settled.get();
        }
        let task_agents = self.task_agents.borrow();
        let mut owner = tool.agent_id.as_deref();
        for _ in 0..MAX_OWNER_DEPTH {
            let Some(id) = owner else {
                break;
            };
            let agent = task_agents.get(id);
            if agent.is_some_and(|agent| agent.is_backgrounded == Some(true)) && self.live_task_ids.borrow().contains(id) {
                return true;
            }
            owner = agent.and_then(|agent| agent.owning_agent_id.as_deref());
        }
        false
    }

    /// `item.completed` for a call whose own result never came: its turn, its owner or its session ended first. Like every event of the call
    /// it rides the call's own turn and carries the call's owner.
    pub(super) fn forced_tool_completion(&self, tool: &ToolInFlight, status: RuntimeItemStatus, raw: RuntimeEventRaw) -> RuntimeEvent {
        RuntimeEvent::new(self.tool_base(tool, raw), RuntimeEventBody::ItemCompleted(tool_item_payload(tool, status)))
    }
}
