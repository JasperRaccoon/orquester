//! Port of apps/daemon/src/agent-host/adapters/grok/loops.ts
//!
//! Grok adapter: loops, the scheduler's prompts (`/loop`, `scheduler_create`, reported as `_x.ai/scheduled_task_*`), each a roster
//! row typed `scheduled` and never live work: each fire is a subagent the CLI spawns itself (fixture 29, observation 52). The
//! session's goal is no roster row: it is the thread's goal (`goal.rs`, goals §6.3; fixture 30, observations 53 and 57).
use super::normalizer_state::{GrokNormalizerState, event, evict_oldest, text_argument};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    RuntimeEvent, RuntimeEventBody, RuntimeEventRaw, RuntimeTaskCompletedStatus, TaskAgentLinkage, TaskCompletedPayload,
    TaskProgressPayload, TaskStartedPayload, TaskUpdatedPayload,
};
use rt::str16;
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// One scheduled prompt (a `/loop`, a `scheduler_create`) by its scheduler task id (fixture 29, observation 52). It runs nothing of
/// its own: each fire is a background subagent the CLI spawns itself, an agent row under its own id, whose end wakes the parent. So
/// its row is typed `scheduled`, which the liveness registry never counts (`INERT_TASK_TYPES`): a week-long loop must not hold a
/// deploy's drain between its fires. It ends when the CLI deletes it, and with the process it lives in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopTrack {
    pub task_id: String,
    /// The CLI's `human_schedule`: `"every 1 minute"`.
    pub schedule: String,
    /// The prompt's first line.
    pub prompt: String,
    pub fires: i64,
    /// Its run: the CLI re-creating an ended loop is a new run, a new launch id.
    pub run: i64,
    /// The launch that numbers its runs (`GrokNormalizerDeps::launch_nonce`): every launch counts from 1, so a run's launch id names
    /// the launch too.
    pub launch: String,
    /// The turn it was created on: every row of the loop rides it, as a shell's do.
    pub turn_id: Option<String>,
    pub live: bool,
}

/// How many loops the normaliser remembers, the live never forgotten.
const LOOPS_REMEMBERED: usize = 256;

/// A text's first non-empty line, trimmed; `None` for none.
fn first_line_of(text: Option<&str>) -> Option<&str> {
    text?.split('\n').map(str16::trim).find(|part| !part.is_empty())
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else { return String::new() };
    let rest = chars.as_str().replace('_', " ");
    // `text[0]` is one UTF-16 unit: half of an astral letter has no upper case.
    if first.len_utf16() > 1 { format!("{first}{rest}") } else { format!("{}{rest}", first.to_uppercase()) }
}

/// `_x.ai/scheduled_task_created` / `_fired` / `_deleted`: the scheduler's own reports of one scheduled prompt, keyed by its task id
/// (fixture 29, observation 52). Created: the loop's row starts, typed `scheduled`, titled by its schedule. Fired: the fire notes
/// itself on that row, status-less and in place; the fire itself is the background subagent the CLI spawns right after. Deleted: the
/// row ends, `stopped` for a `scheduler_delete` (`reason: "deleted"`), `completed` for one that ran its course (`expired`). A report
/// naming a loop this process never saw created starts its row first; a loop already ended ends nothing again, a fire after the
/// adapter's own end notes itself on the ended row, and only the CLI re-creating it opens a new run.
pub fn scheduled_task(state: &GrokNormalizerState, update: &Map<String, Value>, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let Some(task_id) = text_argument(Some(update), "task_id") else { return Vec::new() };
    let kind = update.get("sessionUpdate").and_then(Value::as_str);
    let schedule = text_argument(Some(update), "human_schedule");
    let prompt = first_line_of(text_argument(Some(update), "prompt"));
    let known = state.loops.borrow().get(task_id).cloned();
    if kind == Some("scheduled_task_deleted") {
        let Some(track) = known.filter(|track| track.borrow().live) else { return Vec::new() };
        track.borrow_mut().live = false;
        let reason = text_argument(Some(update), "reason");
        let status = if reason == Some("expired") { RuntimeTaskCompletedStatus::Completed } else { RuntimeTaskCompletedStatus::Stopped };
        let summary = reason.map_or_else(|| "Deleted".to_owned(), capitalized);
        return vec![loop_completed(state, &track, status, Some(summary), Some(raw))];
    }
    let mut events = Vec::new();
    let started = |track: &RefCell<LoopTrack>| {
        let (LoopLinkage { linkage, description }, task_id, turn_id) = loop_row(track);
        let payload = TaskStartedPayload { linkage, task_id, description: Some(description), ..Default::default() };
        event(state, RuntimeEventBody::TaskStarted(payload), turn_id.as_deref(), Some(raw))
    };
    let track = match known {
        None => {
            let track = Rc::new(RefCell::new(LoopTrack {
                task_id: task_id.to_owned(),
                schedule: schedule.unwrap_or("on a schedule").to_owned(),
                prompt: prompt.unwrap_or("").to_owned(),
                fires: 0,
                run: 1,
                launch: state.deps.launch_nonce.clone(),
                turn_id: (state.deps.active_turn_id)(),
                live: true,
            }));
            {
                let mut loops = state.loops.borrow_mut();
                loops.insert(task_id.to_owned(), track.clone());
                evict_oldest(&mut loops, LOOPS_REMEMBERED, |track| !track.borrow().live);
            }
            events.push(started(&track));
            track
        }
        Some(track) => {
            if kind == Some("scheduled_task_created") {
                // The CLI re-created a loop it knows (`scheduler_create` naming its id): new words on a live one, a new run of an ended
                // one.
                let was_live = {
                    let mut track = track.borrow_mut();
                    if let Some(schedule) = schedule {
                        track.schedule = schedule.to_owned();
                    }
                    if let Some(prompt) = prompt {
                        track.prompt = prompt.to_owned();
                    }
                    let was_live = track.live;
                    if !was_live {
                        track.live = true;
                        track.run += 1;
                        track.fires = 0;
                    }
                    was_live
                };
                if was_live {
                    let (LoopLinkage { linkage, description }, task_id, turn_id) = loop_row(&track);
                    let payload = TaskUpdatedPayload { linkage, task_id, description: Some(description), ..Default::default() };
                    events.push(event(state, RuntimeEventBody::TaskUpdated(payload), turn_id.as_deref(), Some(raw)));
                } else {
                    events.push(started(&track));
                }
            }
            track
        }
    };
    if kind == Some("scheduled_task_fired") {
        let fires = {
            let mut track = track.borrow_mut();
            track.fires += 1;
            track.fires
        };
        let (LoopLinkage { linkage, description }, task_id, turn_id) = loop_row(&track);
        let summary = if fires == 1 { "Fired once".to_owned() } else { format!("Fired {fires} times") };
        let payload = TaskProgressPayload { linkage, task_id, description, summary: Some(summary), ..Default::default() };
        events.push(event(state, RuntimeEventBody::TaskProgress(payload), turn_id.as_deref(), Some(raw)));
    }
    events
}

/// A loop's linkage, id and turn, copied out: `event` calls the host.
fn loop_row(track: &RefCell<LoopTrack>) -> (LoopLinkage, String, Option<String>) {
    let track = track.borrow();
    (loop_linkage(&track), track.task_id.clone(), track.turn_id.clone())
}

/// A loop's end. TS spreads the linkage's `description` here too, which the payload does not have and nothing reads.
pub(super) fn loop_completed(
    state: &GrokNormalizerState,
    track: &RefCell<LoopTrack>,
    status: RuntimeTaskCompletedStatus,
    summary: Option<String>,
    raw: Option<&RuntimeEventRaw>,
) -> RuntimeEvent {
    let (LoopLinkage { linkage, .. }, task_id, turn_id) = loop_row(track);
    let payload = TaskCompletedPayload { linkage, summary, ..TaskCompletedPayload::new(task_id, status) };
    event(state, RuntimeEventBody::TaskCompleted(payload), turn_id.as_deref(), raw)
}

/// What [`loop_linkage`] answers; the row's `task_id` is the track's.
#[derive(Clone, Debug, PartialEq)]
pub struct LoopLinkage {
    /// `task_type` (`scheduled`), `title` and `tool_use_id` (`loop-run:<task>:<launch>:<run>`).
    pub linkage: TaskAgentLinkage,
    /// For the rows whose payload has a description.
    pub description: String,
}

/// Every row of a loop: nobody's work but the thread's, never live work (`INERT_TASK_TYPES`). The roster folds its type to a `loop`
/// row, chipped as one; its title is its cadence, then what it does.
pub fn loop_linkage(track: &LoopTrack) -> LoopLinkage {
    let cadence = capitalized(&track.schedule);
    let LoopTrack { task_id, launch, run, prompt, .. } = track;
    LoopLinkage {
        linkage: TaskAgentLinkage {
            task_type: Some("scheduled".to_owned()),
            title: Some(if prompt.is_empty() { cadence.clone() } else { format!("{cadence}: {prompt}") }),
            tool_use_id: Some(format!("loop-run:{task_id}:{launch}:{run}")),
            ..Default::default()
        },
        description: if prompt.is_empty() { cadence } else { prompt.clone() },
    }
}
