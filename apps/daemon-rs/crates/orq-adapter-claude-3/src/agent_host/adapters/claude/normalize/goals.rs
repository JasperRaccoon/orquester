//! `normalize.ts` 4141–4605: the CLI's `/goal` (goals §6.1).
use super::ClaudeNormalizer;
use super::events::{EventExtra, sdk_raw};
use claude_sdk::SDKMessage;
use orq_adapter_claude_2::agent_host::adapters::claude::goal::{
    ClaudeGoalCommandOutput, ClaudeGoalDecision, ClaudeGoalStatusRow, ClaudeTranscriptGoal, GOAL_COMMAND_NAME, GOAL_WAITING_BACKGROUND_PHASE,
    GoalRevision, ended_goal, goal_ending_of, local_command_output_text, match_goal_stop_hook_feedback, parse_active_goal_value,
    parse_goal_check_in, parse_goal_command_output, revise_goal,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentGoal, AgentGoalChange, AgentGoalStatus, RuntimeEvent, RuntimeEventBody, RuntimeEventRaw, is_unfinished_goal,
};
use rt::json::{self, Value};
use serde_json::json;

/// What [`ClaudeNormalizer::apply_goal_transcript_rows`] is told about its read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoalTranscriptRead {
    pub turn_id: Option<String>,
    /// Background work was live when the turn ended.
    pub background_live: bool,
    pub at_turn_end: bool,
    /// [`ClaudeNormalizer::goal_epoch`] as it was when the read was asked for; a goal (re)started since makes the whole read moot.
    pub epoch: Option<i64>,
}

/// Where goal news came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GoalSource {
    Stdout,
    Transcript,
    Session,
}

/// What `goal_events` applies.
struct GoalUpdate {
    change: AgentGoalChange,
    goal: Option<AgentGoal>,
    previous: Option<AgentGoal>,
    /// Explicit: a frame's update belongs to the turn in flight, a transcript read's to the turn that ended, a resume's to none.
    turn_id: Option<String>,
    raw: RuntimeEventRaw,
    source: GoalSource,
    immediate: bool,
}

/// `raw` of a goal frame, which names the frame's own type.
fn goal_frame_raw(method: &str, message_type: &str, message: &SDKMessage) -> RuntimeEventRaw {
    RuntimeEventRaw { message_type: Some(message_type.to_owned()), ..sdk_raw(method, message.as_value().clone()) }
}

/// A revision of the phase alone; `None` drops it.
fn phase_revision(phase: Option<&str>) -> GoalRevision {
    GoalRevision { phase: Some(phase.map(str::to_owned)), ..Default::default() }
}

impl ClaudeNormalizer {
    /// The tracked goal, unless it is over.
    fn running_goal(&self) -> Option<AgentGoal> {
        self.goals.goal().filter(|goal| is_unfinished_goal(Some(goal)))
    }

    /// The `/goal` command's own output (goals §6.1.2): the `<synthetic>` frame whose `local_command_run.command` is `goal`. A refusal, and any
    /// other text, means nothing.
    pub(super) fn goal_command_events(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        if json::get_str(message, &["local_command_run", "command"]) != Some(GOAL_COMMAND_NAME) {
            return Vec::new();
        }
        let content = json::get(message, &["message", "content"]);
        let Some(text) = local_command_output_text(content, message.get("local_command_source")) else {
            return Vec::new();
        };
        let running = self.running_goal();
        let update = |change: AgentGoalChange, goal: Option<AgentGoal>, previous: Option<AgentGoal>| {
            self.goal_events(GoalUpdate {
                change,
                goal,
                previous,
                turn_id: self.active_turn_id(),
                raw: goal_frame_raw("claude/assistant/goal", "assistant", message),
                source: GoalSource::Stdout,
                immediate: false,
            })
        };
        match parse_goal_command_output(&text, running.as_ref().map(|goal| goal.objective.as_str())) {
            ClaudeGoalCommandOutput::Set { objective } => {
                let replaces = running.is_some_and(|running| running.objective != objective);
                let change = if replaces { AgentGoalChange::Replaced } else { AgentGoalChange::Set };
                let goal = AgentGoal {
                    rounds: Some(0.0),
                    set_at: Some(self.clock.now_iso()),
                    ..AgentGoal::new(objective, AgentGoalStatus::Active)
                };
                update(change, Some(goal), None)
            }
            ClaudeGoalCommandOutput::Cleared { objective } => {
                let previous = match running {
                    Some(running) if running.objective == objective => ended_goal(&running, AgentGoalChange::Cleared, None),
                    _ => AgentGoal::new(objective, AgentGoalStatus::Active),
                };
                update(AgentGoalChange::Cleared, None, Some(previous))
            }
            // The CLI has no goal. Only news when this session thought it had one.
            ClaudeGoalCommandOutput::None => match running {
                None => Vec::new(),
                Some(running) => {
                    update(AgentGoalChange::Cleared, None, Some(ended_goal(&running, AgentGoalChange::Cleared, None)))
                }
            },
            ClaudeGoalCommandOutput::Active { objective, rounds, last_check } => match running {
                Some(running) if running.objective == objective => {
                    let revision = GoalRevision { rounds: Some(rounds), last_check: Some(last_check), ..Default::default() };
                    update(AgentGoalChange::Progress, Some(revise_goal(&running, revision)), None)
                }
                _ => {
                    let goal =
                        AgentGoal { rounds: Some(rounds), last_check, ..AgentGoal::new(objective, AgentGoalStatus::Active) };
                    update(AgentGoalChange::Restored, Some(goal), None)
                }
            },
            ClaudeGoalCommandOutput::Other => Vec::new(),
        }
    }

    /// The CLI's goal frames among the `user` messages (goals §6.1.3): a main-thread, `isSynthetic`, plain-string body. `None` for anything else,
    /// including another hook's Stop-hook feedback, which keeps the ordinary handling. Neither frame is ever a conversation item.
    pub(super) fn goal_user_frame(&self, message: &SDKMessage) -> Option<Vec<RuntimeEvent>> {
        let nested = message.get("parent_tool_use_id").is_some_and(|parent| !parent.is_null());
        if message.get("isSynthetic") != Some(&Value::Bool(true)) || nested {
            return None;
        }
        let content = json::get_str(message, &["message", "content"])?;
        let running = self.running_goal();
        let update = |change: AgentGoalChange, goal: AgentGoal| {
            self.goal_events(GoalUpdate {
                change,
                goal: Some(goal),
                previous: None,
                turn_id: self.active_turn_id(),
                raw: goal_frame_raw("claude/user/goal", "user", message),
                source: GoalSource::Stdout,
                immediate: false,
            })
        };
        if let Some(check_in) = parse_goal_check_in(content) {
            // The evaluation was deferred for background work, long enough for the CLI to nudge the model about it.
            let Some(running) = running else {
                return Some(Vec::new());
            };
            let phase = check_in.background_running.then_some(GOAL_WAITING_BACKGROUND_PHASE);
            return Some(update(AgentGoalChange::Progress, revise_goal(&running, phase_revision(phase))));
        }
        let running = running?;
        let feedback = match_goal_stop_hook_feedback(content, &running.objective)?;
        // A "not met" check: the turn goes on, one round more.
        let revision = GoalRevision {
            rounds: Some(running.rounds.unwrap_or(0.0) + 1.0),
            last_check: Some(Some(feedback.reason).filter(|reason| !reason.is_empty())),
            phase: Some(None),
            ..Default::default()
        };
        Some(update(AgentGoalChange::Checked, revise_goal(&running, revision)))
    }

    /// `active_goal` (goals §6.1.6). A value moves the tracked goal (`checked` when a new round brought a verdict), names a goal this session did
    /// not know (`restored`), or, `null`, says the goal is gone, which only the transcript can say more about.
    pub(super) fn handle_active_goal(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        let Some(value) = parse_active_goal_value(message.get("value")) else {
            return Vec::new();
        };
        let running = self.running_goal();
        let Some(value) = value else {
            if running.is_some()
                && let Some(on_goal_transcript_check) = &self.options.on_goal_transcript_check
            {
                on_goal_transcript_check();
            }
            return Vec::new();
        };
        let (change, goal) = match running {
            Some(running) if running.objective == value.condition => {
                let checked = value.iterations > running.rounds.unwrap_or(0.0) && value.last_reason.is_some();
                let revision = GoalRevision {
                    rounds: Some(value.iterations),
                    last_check: Some(value.last_reason),
                    phase: checked.then_some(None),
                    ..Default::default()
                };
                let change = if checked { AgentGoalChange::Checked } else { AgentGoalChange::Progress };
                (change, revise_goal(&running, revision))
            }
            _ => {
                let goal = AgentGoal {
                    rounds: Some(value.iterations),
                    last_check: value.last_reason,
                    set_at: value.set_at,
                    ..AgentGoal::new(value.condition, AgentGoalStatus::Active)
                };
                (AgentGoalChange::Restored, goal)
            }
        };
        self.goal_events(GoalUpdate {
            change,
            goal: Some(goal),
            previous: None,
            turn_id: self.active_turn_id(),
            raw: goal_frame_raw("claude/active_goal", "active_goal", message),
            source: GoalSource::Stdout,
            immediate: false,
        })
    }

    /// What the CLI's transcript said after a turn ended (goals §6.1.4): a met, impossible or error-cleared row of the running goal ends it, and,
    /// at a turn end, a goal still running is `waiting-background` exactly while background work was live when the turn ended, because the CLI
    /// skips the evaluation then.
    pub fn apply_goal_transcript_rows(&self, rows: &[ClaudeGoalStatusRow], input: GoalTranscriptRead) -> Vec<RuntimeEvent> {
        if input.epoch.is_some_and(|epoch| epoch != self.goal_epoch()) {
            return Vec::new();
        }
        let mut events = Vec::new();
        for row in rows {
            let Some(tracked) = self.running_goal() else {
                break;
            };
            // Nothing for a set or post-compaction sentinel, or a check stdout already told.
            let Some(ending) = goal_ending_of(row).filter(|_| row.condition == tracked.objective) else {
                continue;
            };
            events.extend(self.goal_events(GoalUpdate {
                change: ending,
                goal: None,
                previous: Some(ended_goal(&tracked, ending, Some(row))),
                turn_id: input.turn_id.clone(),
                raw: sdk_raw("claude/transcript/goal_status", json::to_value(row)),
                source: GoalSource::Transcript,
                immediate: false,
            }));
        }
        if input.at_turn_end
            && let Some(tracked) = self.running_goal()
        {
            let phase = input.background_live.then_some(GOAL_WAITING_BACKGROUND_PHASE);
            if tracked.phase.as_deref() != phase {
                events.extend(self.goal_events(GoalUpdate {
                    change: AgentGoalChange::Progress,
                    goal: Some(revise_goal(&tracked, phase_revision(phase))),
                    previous: None,
                    turn_id: input.turn_id,
                    raw: sdk_raw("claude/goal/turn-end", json!({ "backgroundLive": input.background_live })),
                    source: GoalSource::Transcript,
                    immediate: false,
                }));
            }
        }
        events
    }

    /// A resumed session's goal, against the fold's (goals §6.1.5). `--resume` re-arms whatever the transcript's last `goal_status` row left running
    /// and says nothing about it, so the comparison is the only news there will be. None of it belongs to a turn. `epoch` as in
    /// [`GoalTranscriptRead::epoch`].
    pub fn reconcile_transcript_goal(&self, found: &ClaudeTranscriptGoal, epoch: Option<i64>) -> Vec<RuntimeEvent> {
        if epoch.is_some_and(|epoch| epoch != self.goal_epoch()) {
            return Vec::new();
        }
        let update = |change: AgentGoalChange, goal: Option<AgentGoal>, previous: Option<AgentGoal>| {
            self.goal_events(GoalUpdate {
                change,
                goal,
                previous,
                turn_id: None,
                raw: sdk_raw("claude/transcript/restore", json::to_value(found)),
                source: GoalSource::Transcript,
                immediate: false,
            })
        };
        match (found, self.running_goal()) {
            // The same goal, in a new process, which has nothing in the background, so a waiting phase from the last one is stale.
            (ClaudeTranscriptGoal::Active { objective }, Some(running)) if running.objective == *objective => {
                if running.phase.as_deref() != Some(GOAL_WAITING_BACKGROUND_PHASE) {
                    return Vec::new();
                }
                update(AgentGoalChange::Progress, Some(revise_goal(&running, phase_revision(None))), None)
            }
            (ClaudeTranscriptGoal::Active { objective }, _) => {
                let goal = AgentGoal { rounds: Some(0.0), ..AgentGoal::new(objective.as_str(), AgentGoalStatus::Active) };
                update(AgentGoalChange::Restored, Some(goal), None)
            }
            (_, None) => Vec::new(),
            (ClaudeTranscriptGoal::Ended { row }, Some(running)) => {
                let ending = goal_ending_of(row).filter(|_| row.condition == running.objective).unwrap_or(AgentGoalChange::Cleared);
                let row = Some(row).filter(|_| ending != AgentGoalChange::Cleared);
                update(ending, None, Some(ended_goal(&running, ending, row)))
            }
            (ClaudeTranscriptGoal::None, Some(running)) => {
                update(AgentGoalChange::Cleared, None, Some(ended_goal(&running, AgentGoalChange::Cleared, None)))
            }
        }
    }

    /// A throttled `progress`, once it is due (goals §6).
    pub fn flush_goal_progress(&self) -> Vec<RuntimeEvent> {
        let decision = self.goals.flush_progress();
        let raw = sdk_raw("claude/goal/progress", json!({ "goal": json::to_value(&self.goals.goal()) }));
        self.goal_decision_events(decision, self.active_turn_id(), raw)
    }

    /// The goal as this session ends (goals §6): the CLI's background work dies with its process, so a `waiting-background` phase is dropped, and a
    /// `progress` the throttle was holding goes out, both NOW, unthrottled, because the flush timer goes with the session. The session's teardown
    /// calls this before `session.exited`, which nothing may follow.
    pub fn goal_at_session_end(&self) -> Vec<RuntimeEvent> {
        let Some(tracked) = self.running_goal() else {
            return Vec::new();
        };
        let raw = sdk_raw("claude/goal/session-end", json!({ "goal": json::to_value(&tracked) }));
        let waiting = tracked.phase.as_deref() == Some(GOAL_WAITING_BACKGROUND_PHASE);
        let goal = if waiting { revise_goal(&tracked, phase_revision(None)) } else { tracked };
        self.goal_events(GoalUpdate {
            change: AgentGoalChange::Progress,
            goal: Some(goal),
            previous: None,
            turn_id: None,
            raw,
            source: GoalSource::Session,
            immediate: true,
        })
    }

    /// Every goal update goes through here: the tracker decides, this builds.
    ///
    /// A goal update the CLI's **stdout** caused, one that went out or a run that starts, is the latest word about the goal, so every transcript
    /// read asked for before it is moot ([`Self::goal_epoch`]). A stdout frame that changed nothing, or a progress the throttle holds back, is not
    /// news and moves nothing. A stdout set, replace or restore starts a run, judged from here on (`on_goal_set_point`). What the **transcript**
    /// says moves neither: it IS the read.
    fn goal_events(&self, input: GoalUpdate) -> Vec<RuntimeEvent> {
        let decision = self.goals.apply(input.change, input.goal, input.previous, input.immediate);
        if input.source == GoalSource::Stdout {
            let starts_run = matches!(input.change, AgentGoalChange::Set | AgentGoalChange::Replaced | AgentGoalChange::Restored);
            if starts_run || matches!(decision, ClaudeGoalDecision::Emit { .. }) {
                self.goal_epoch_count.set(self.goal_epoch_count.get() + 1);
            }
            if starts_run && let Some(on_goal_set_point) = &self.options.on_goal_set_point {
                on_goal_set_point();
            }
        }
        self.goal_decision_events(decision, input.turn_id, input.raw)
    }

    /// The tracker's decision as an event, or as the deferral the session is told about.
    fn goal_decision_events(&self, decision: ClaudeGoalDecision, turn_id: Option<String>, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        match decision {
            ClaudeGoalDecision::Deferred { due_at_ms } => {
                if let Some(on_goal_progress_deferred) = &self.options.on_goal_progress_deferred {
                    on_goal_progress_deferred(due_at_ms);
                }
                Vec::new()
            }
            ClaudeGoalDecision::Unchanged => Vec::new(),
            ClaudeGoalDecision::Emit { payload } => {
                let base = self.base(EventExtra { turn_id, raw: Some(raw), ..Default::default() });
                vec![RuntimeEvent::new(base, RuntimeEventBody::ThreadGoalUpdated(payload))]
            }
        }
    }
}

#[cfg(test)]
#[path = "../normalize_goal_test.rs"]
mod normalize_goal_test;
