//! Port of apps/daemon/src/agent-host/adapters/grok/goal.ts
//!
//! Grok adapter: the provider's goal, mirrored (goals §3.3, §6.3).
//!
//! `/goal <objective>` is forwarded to the CLI, which runs the WHOLE goal inside one `session/prompt` turn (a planner, worker
//! rounds, one to three verifiers) and reports it on the private channel as `goal_updated`: the goal's entire state, on every
//! change and again whenever its counters move, sometimes twice byte for byte (fixtures README observations 53, 57). This module
//! turns that stream into `thread.goal.updated` payloads: one per real change, `progress` throttled (a phase move excepted),
//! replayed history held back and compared once, after the load.
//!
//! Every read of a frame is field-wise with a fallback: a malformed field is dropped, a malformed frame is a debug line, never an
//! error and never a `runtime.warning` (goals §7 item 3).
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentGoal, GoalUpdatedPayload};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// What a [`GrokGoalTracker`] starts from.
#[derive(Clone)]
pub struct GrokGoalTrackerOptions {
    /// The goal the thread shows (`StartSessionInput.knownGoal`); `None`: none.
    pub known_goal: Option<AgentGoal>,
    pub now: Rc<dyn Fn() -> i64>,
    /// A line for the debug log, with its detail.
    pub debug: Option<Rc<dyn Fn(&str, Option<&Value>)>>,
}

rt::string_enum! {
    /// How a session began.
    pub enum GrokSessionOpened { New = "new", Load = "load" }
}

/// One session's view of its goal (goals §6): the goal the thread SHOWS (seeded from `known_goal`, then every update emitted) and
/// the provider's own latest state, which a throttled `progress` or a replay can put ahead of it.
///
/// Every USABLE frame, live or replayed, moves the frame memory (the last event, the last verdict, the check that verdict made),
/// because that memory describes the provider's stream, not what was shown: after a load, the first live frame repeating the
/// replayed state is not news. A frame this tracker cannot use moves none of it. Only the byte-for-byte memory sees every frame.
///
/// No timers, deliberately. A throttled `progress` is not recorded as shown, so it goes out with the next frame that still differs
/// from what is shown, or, when the session ends first, as the next session's [`reconcile`](Self::reconcile).
pub struct GrokGoalTracker {
    options: GrokGoalTrackerOptions,
    state: RefCell<GoalState>,
}

/// What moves as frames arrive.
#[derive(Default)]
struct GoalState {
    /// The goal the thread shows.
    shown: Option<AgentGoal>,
    /// The provider's goal as its rows say: `Some(None)` once a row cleared it, `None` while no goal row has been seen in this
    /// session at all, which means "none" for a fresh session and nothing for a load.
    provider: Option<Option<AgentGoal>>,
}

impl GrokGoalTracker {
    /// `new GrokGoalTracker(options)`. `known_goal` is parsed rather than trusted.
    pub fn new(options: GrokGoalTrackerOptions) -> Self {
        todo!()
    }

    /// A LIVE `goal_updated` body: the update to emit, or `None` when it is no news.
    pub fn live(&self, update: &Value) -> Option<GoalUpdatedPayload> {
        todo!()
    }

    /// A REPLAYED body (`session/load`, goals §6.3 item 4): the past. It moves the provider's state and the frame memory and is
    /// never emitted.
    pub fn replayed(&self, update: &Value) {
        todo!()
    }

    /// Once, when the session is up (goals §6.3 item 4): the provider's goal as its rows left it, against the goal the thread
    /// shows. `opened` decides what NO goal row means:
    /// - a FRESH session (`New`) has no goal by definition, so the provider's goal is none;
    /// - a LOAD (`Load`) speaks only on evidence: a replay without goal rows proves nothing, so that is no update; the provider's
    ///   next goal frame corrects the thread.
    ///
    /// Then, at most one update:
    /// - the provider has none, and the thread shows one unfinished: `cleared`;
    /// - the thread shows a goal running and the provider's last goal ENDED: the same goal is `achieved`/`failed`; another goal
    ///   means the one shown is gone, `cleared`, and nothing is said of the other;
    /// - a finished goal while the thread shows nothing running: nothing;
    /// - the same goal, objective and status, only its progress moved: `progress`;
    /// - anything else unfinished: `restored`;
    /// - nothing either side, or the same state: nothing.
    pub fn reconcile(&self, opened: GrokSessionOpened) -> Option<GoalUpdatedPayload> {
        todo!()
    }
}

/// The `/goal <objective>` a replayed goal-set block stands for, or `None` for any other text (goals §6.3 item 5).
///
/// Grok replays the goal's user message as a ~6 KB `<system-reminder>` block (`A goal has been set: <objective>`, then the goal
/// workflow's standing instructions), never the `/goal …` the user typed. Only a message that LEADS with such a block, whose
/// first line sets the goal, is one. The objective runs to the block's own next sentence, so one with blank lines in it survives;
/// without that sentence, to whichever comes first, a blank line or the end of the block. Text after the block is the user's, and
/// stays beneath the `/goal` line.
pub fn goal_command_from_reminder(message: &str) -> Option<String> {
    todo!()
}
