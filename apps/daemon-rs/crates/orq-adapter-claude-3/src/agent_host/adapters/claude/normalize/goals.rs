//! `normalize.ts` 4141–4605: the CLI's `/goal` (goals §6.1).
use super::ClaudeNormalizer;
use claude_sdk::SDKMessage;
use orq_adapter_claude_2::agent_host::adapters::claude::goal::{ClaudeGoalDecision, ClaudeGoalStatusRow, ClaudeTranscriptGoal};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentGoal, AgentGoalChange, RuntimeEvent, RuntimeEventRaw};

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

impl ClaudeNormalizer {
    /// The `/goal` command's own output (goals §6.1.2): the `<synthetic>` frame whose `local_command_run.command` is `goal`. A refusal, and any
    /// other text, means nothing.
    pub(super) fn goal_command_events(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The CLI's goal frames among the `user` messages (goals §6.1.3): a main-thread, `isSynthetic`, plain-string body. `None` for anything else,
    /// including another hook's Stop-hook feedback, which keeps the ordinary handling. Neither frame is ever a conversation item.
    pub(super) fn goal_user_frame(&self, message: &SDKMessage) -> Option<Vec<RuntimeEvent>> {
        todo!()
    }

    /// `active_goal` (goals §6.1.6). A value moves the tracked goal (`checked` when a new round brought a verdict), names a goal this session did
    /// not know (`restored`), or, `null`, says the goal is gone, which only the transcript can say more about.
    pub(super) fn handle_active_goal(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// What the CLI's transcript said after a turn ended (goals §6.1.4): a met, impossible or error-cleared row of the running goal ends it, and,
    /// at a turn end, a goal still running is `waiting-background` exactly while background work was live when the turn ended, because the CLI
    /// skips the evaluation then.
    pub fn apply_goal_transcript_rows(&self, rows: &[ClaudeGoalStatusRow], input: GoalTranscriptRead) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// A resumed session's goal, against the fold's (goals §6.1.5). `--resume` re-arms whatever the transcript's last `goal_status` row left running
    /// and says nothing about it, so the comparison is the only news there will be. None of it belongs to a turn. `epoch` as in
    /// [`GoalTranscriptRead::epoch`].
    pub fn reconcile_transcript_goal(&self, found: &ClaudeTranscriptGoal, epoch: Option<i64>) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// A throttled `progress`, once it is due (goals §6).
    pub fn flush_goal_progress(&self) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The goal as this session ends (goals §6): the CLI's background work dies with its process, so a `waiting-background` phase is dropped, and a
    /// `progress` the throttle was holding goes out, both NOW, unthrottled, because the flush timer goes with the session. The session's teardown
    /// calls this before `session.exited`, which nothing may follow.
    pub fn goal_at_session_end(&self) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Every goal update goes through here: the tracker decides, this builds.
    ///
    /// A goal update the CLI's **stdout** caused, one that went out or a run that starts, is the latest word about the goal, so every transcript
    /// read asked for before it is moot ([`Self::goal_epoch`]). A stdout frame that changed nothing, or a progress the throttle holds back, is not
    /// news and moves nothing. A stdout set, replace or restore starts a run, judged from here on (`on_goal_set_point`). What the **transcript**
    /// says moves neither: it IS the read.
    fn goal_events(&self, input: GoalUpdate) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The tracker's decision as an event, or as the deferral the session is told about.
    fn goal_decision_events(&self, decision: ClaudeGoalDecision, turn_id: Option<String>, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        todo!()
    }
}
