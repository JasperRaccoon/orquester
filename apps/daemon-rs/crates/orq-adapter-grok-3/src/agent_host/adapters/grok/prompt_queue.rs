//! Port of apps/daemon/src/agent-host/adapters/grok/prompt-queue.ts
//!
//! Grok adapter: the CLI's prompt queue, as `_x.ai/queue/changed` reports it, and the turns the CLI's own prompts (its wakes) get from it:
//! which running prompt is ours and which the CLI started on its own, the wakes waiting for the turn open before them to settle, and the
//! frames that wait with them.
//!
//! One rule, shared by the session (`session.rs`) and the capture-replay driver (`testing/capture_driver.rs`), the same [`GrokWakes`], so
//! the two cannot drift. Captured on 2026-09-25 (the Grok fixtures README, observation 40).
use indexmap::IndexSet;
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::GrokNormalizer;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// How many prompt ids are remembered, oldest forgotten first; memory only.
const PROMPT_IDS_REMEMBERED: usize = 256;

/// How many frames wait for a waiting wake's turn ([`GrokWakes::offer`]). The wait normally lasts until the turn open before it settles (15 ms
/// and one hook frame in fixture 20), so this bound only matters for a long wait (a steer, or a wake that starts during a
/// `session/set_model` round trip): past it the held frames join the open turn, in order. Nothing is dropped.
const HELD_FRAMES_MAX: usize = 256;

/// A monitor's line wakes the agent under this prompt id prefix (fixture 20).
const MONITOR_LINE_PROMPT_PREFIX: &str = "notifications-";

/// A prompt the CLI started itself: a background subagent's end (`subagent-completed-<id>`), a monitor's line (`notifications-<uuid>`) or a
/// monitor's end (`task-completed-<id>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliPrompt {
    pub prompt_id: String,
    /// The monitors whose lines the prompt carries: the `task_id` of every `<monitor-event … task_id="…">` block in its `runningText`
    /// (fixture 20). The wake IS those monitors reporting, just before its turn starts.
    pub monitor_task_ids: Vec<String>,
}

/// What one parent-session `_x.ai/queue/changed` says.
enum QueueObservation {
    /// One of ours is running (it was listed first): the turn claims it.
    Ours(String),
    /// The CLI started a prompt of its own, first seen now.
    Cli(CliPrompt),
    /// Nothing is running: the first listed entry, if any, may claim the turn.
    Queued(Option<String>),
    /// A running prompt already known: nothing new.
    Known,
}

/// The monitors a CLI prompt's `runningText` carries lines of. Any attribute order: the id is read wherever the block names it.
fn monitor_task_ids_in(running_text: Option<&Value>) -> Vec<String> {
    let Some(text) = running_text.and_then(Value::as_str) else { return Vec::new() };
    let ids: IndexSet<&str> = rt::re!(r#"<monitor-event\b[^>]*\btask_id="([^"]+)""#, "g").match_all(text).filter_map(|found| found.get(1)).collect();
    ids.into_iter().map(str::to_owned).collect()
}

/// The prompt a frame of the PARENT session names: a `session/update`'s `_meta.promptId`, a private-channel update's own `prompt_id` (hooks,
/// `turn_completed`, `last_turn_summary`) else its `_meta.promptId`.
fn frame_prompt_id(params: &Value) -> Option<&str> {
    let own = params.get("update").and_then(|update| update.get("prompt_id"));
    let meta = params.get("_meta").and_then(|meta| meta.get("promptId"));
    [own, meta].into_iter().flatten().filter_map(Value::as_str).find(|id| !id.is_empty())
}

fn remember_bounded(set: &RefCell<IndexSet<String>>, value: &str) {
    let mut set = set.borrow_mut();
    set.shift_remove(value);
    set.insert(value.to_owned());
    if set.len() > PROMPT_IDS_REMEMBERED {
        set.shift_remove_index(0);
    }
}

/// Whether a frame's `sessionId` is the thread's own ACP session rather than a subagent's child session, which streams under its own id
/// (fixture 15). A frame naming no session, or one read before `session/new` answered, is the parent's.
pub fn is_parent_session_id(parent_session_id: &str, session_id: Option<&Value>) -> bool {
    match session_id.and_then(Value::as_str) {
        Some(session_id) => parent_session_id.is_empty() || session_id == parent_session_id,
        None => true,
    }
}

/// A CLI prompt announced while a turn was open, waiting for it to settle.
struct PendingWake {
    prompt: CliPrompt,
    /// Its `turn_completed` came, held or not: the CLI runs it no longer, so a cancel sent now does not end it.
    finished: Cell<bool>,
    /// Its frames stopped waiting: they joined the open turn, in order (too many held, or a card opening on that turn). It still gets a turn
    /// of its own when that turn settles, for whatever it streams after, unless it finished before, when there is nothing left to give one.
    merged: Cell<bool>,
}

/// The prompt queue's bookkeeping. **The rule**: every prompt a client sends is first LISTED in `entries`, then named `runningPromptId`; a
/// prompt the CLI starts itself goes straight to `runningPromptId`, never listed (every capture, fixtures 15-23). And the CLI runs one prompt
/// at a time, in order: a CLI prompt announced while a turn of ours is still settling is already the one running, and waits here for that
/// turn to settle.
#[derive(Default)]
struct GrokPromptQueue {
    listed: RefCell<IndexSet<String>>,
    cli: RefCell<IndexSet<String>>,
    pending: RefCell<Vec<Rc<PendingWake>>>,
}

impl GrokPromptQueue {
    /// One `_x.ai/queue/changed` of the parent session.
    fn observe(&self, params: &Value) -> QueueObservation {
        let entries = params.get("entries").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        let id_of = |entry: &Value| entry.get("id").and_then(Value::as_str).map(str::to_owned);
        for id in entries.iter().filter_map(id_of) {
            remember_bounded(&self.listed, &id);
        }
        let Some(running) = params.get("runningPromptId").and_then(Value::as_str) else {
            return QueueObservation::Queued(entries.first().and_then(id_of));
        };
        if self.listed.borrow().contains(running) {
            return QueueObservation::Ours(running.to_owned());
        }
        if self.is_cli_prompt(running) {
            return QueueObservation::Known;
        }
        remember_bounded(&self.cli, running);
        QueueObservation::Cli(CliPrompt { prompt_id: running.to_owned(), monitor_task_ids: monitor_task_ids_in(params.get("runningText")) })
    }

    /// A prompt the CLI started itself: never a turn of ours to claim.
    fn is_cli_prompt(&self, prompt_id: &str) -> bool {
        self.cli.borrow().contains(prompt_id)
    }

    /// Hold a CLI prompt until the turn now open settles.
    fn pend(&self, prompt: CliPrompt) {
        let mut pending = self.pending.borrow_mut();
        pending.push(Rc::new(PendingWake { prompt, finished: Cell::new(false), merged: Cell::new(false) }));
        let over = pending.len().saturating_sub(PROMPT_IDS_REMEMBERED);
        pending.drain(..over);
    }

    /// The next CLI prompt waiting for a turn, taken.
    fn take_pending(&self) -> Option<CliPrompt> {
        let mut pending = self.pending.borrow_mut();
        (!pending.is_empty()).then(|| pending.remove(0).prompt.clone())
    }

    /// The waiting CLI prompt a frame names, if it waits.
    fn waiting(&self, prompt_id: &str) -> Option<Rc<PendingWake>> {
        self.pending.borrow().iter().find(|wake| wake.prompt.prompt_id == prompt_id).cloned()
    }

    fn has_pending(&self) -> bool {
        !self.pending.borrow().is_empty()
    }

    fn pending_ids(&self) -> Vec<String> {
        self.pending.borrow().iter().map(|wake| wake.prompt.prompt_id.clone()).collect()
    }

    /// Forget a waiting CLI prompt (a cancel ended it, or it ended while merged).
    fn drop_pending(&self, prompt_id: &str) {
        let mut pending = self.pending.borrow_mut();
        if let Some(index) = pending.iter().position(|wake| wake.prompt.prompt_id == prompt_id) {
            pending.remove(index);
        }
    }

    /// The CLI prompt a `session/cancel` sent now would end: the NEWEST waiting one that has not finished. The CLI runs it, one prompt at a time
    /// (fixtures 05, 23: a cancel ends the running prompt; 21: with none running it ends none). One whose `turn_completed` already came is over,
    /// and keeps its turn.
    fn newest_running(&self) -> Option<CliPrompt> {
        self.pending.borrow().iter().rev().find(|wake| !wake.finished.get()).map(|wake| wake.prompt.clone())
    }

    /// Every waiting prompt's frames stop waiting ([`PendingWake::merged`]).
    fn merge_all(&self) {
        for wake in self.pending.borrow().iter() {
            wake.merged.set(true);
        }
    }

    fn clear_pending(&self) {
        self.pending.borrow_mut().clear();
    }
}

/// What a session (or the capture-replay driver) does for [`GrokWakes`]. Called with no borrow of the wakes' state held: a method may call
/// back into them.
pub trait WakeHost {
    /// A turn is open and unsettled: a CLI prompt announced now waits for it.
    fn turn_open(&self) -> bool;
    /// Open the CLI prompt's own turn (`turn.started`); its re-arms and held frames follow.
    fn open_turn(&self, prompt: &CliPrompt);
    /// Rows the coordinator makes: the monitors a wake re-arms.
    fn emit(&self, events: Vec<RuntimeEvent>);
    /// A prompt of ours seen running or first in the queue: the open turn's provider id.
    fn note_prompt(&self, prompt_id: &str);
    fn debug(&self, message: &str, detail: Value);
}

/// [`GrokWakes::new`]'s options.
#[derive(Clone)]
pub struct WakeOptions {
    /// The thread's own ACP session id; `""` until `session/new` answers.
    pub parent_session_id: Rc<dyn Fn() -> String>,
}

/// The turns the CLI's own prompts get, and the frames that wait for them.
///
/// A CLI prompt announced while no turn is open gets its turn at once. One announced while a turn is still open (ours settling, fixture 20, or
/// ours continued by a steer) waits for that turn to settle, and so do its frames: **a frame of the parent that names a waiting prompt starts
/// a hold, and every frame after it, of any session, naming anything or nothing, queues behind it** until the waiting prompt's turn opens,
/// when they are handed back through the same gate in arrival order. The order is the point: a woken parent's `spawn_subagent` call names its
/// prompt, and the `subagent_spawned` that follows names none; handled first, it started a second, phantom agent. A held `turn_completed` is
/// its prompt's end.
///
/// **A held frame is never discarded.** When a waiting prompt can no longer get its own turn, or its frames can wait no longer, what is held
/// joins the open turn, in order, merged but kept:
/// - too many held, or a card opening on the open turn (the session's call, [`Self::merge`]): the waiting prompts keep a turn of their own for
///   what they stream after the open one settles, unless they finished by then;
/// - a cancel ([`Self::cancel_ends`]): the newest waiting prompt still running ends with it, and gets no turn;
/// - our own prompt running ([`Self::queue_changed`]): every waiting prompt is over, and none can get a turn before ours, which it continues;
/// - the session stopping or its process exiting ([`Self::drop_waiting`]).
pub struct GrokWakes {
    queue: GrokPromptQueue,
    held: RefCell<Vec<Box<dyn FnOnce()>>>,
    normalizer: Rc<GrokNormalizer>,
    host: Rc<dyn WakeHost>,
    options: WakeOptions,
}

impl GrokWakes {
    /// `normalizer`: only its `rearm_monitors` is called.
    pub fn new(normalizer: Rc<GrokNormalizer>, host: Rc<dyn WakeHost>, options: WakeOptions) -> Self {
        Self { queue: GrokPromptQueue::default(), held: RefCell::default(), normalizer, host, options }
    }

    /// A prompt the CLI started itself: never a turn of ours to claim.
    pub fn is_cli_prompt(&self, prompt_id: &str) -> bool {
        self.queue.is_cli_prompt(prompt_id)
    }

    /// Whether the prompt the CLI runs now is one of its own still waiting for a turn: it runs one prompt at a time, so a waiting prompt that
    /// has not finished is the one running (fixture 20's window, while ours settles).
    pub fn waiting_prompt_runs(&self) -> bool {
        self.queue.newest_running().is_some()
    }

    /// One `_x.ai/queue/changed` of the parent session.
    pub fn queue_changed(&self, params: &Value) {
        match self.queue.observe(params) {
            QueueObservation::Ours(prompt_id) => {
                // Our prompt runs, so every prompt of the CLI's own still waiting is over (one prompt at a time), and none can get a turn before
                // ours, which this prompt continues (a steer; a prompt sent after a wake started during the `set_model` round trip).
                self.drop_waiting("our prompt runs while the CLI's own prompts wait for a turn");
                self.host.note_prompt(&prompt_id);
            }
            QueueObservation::Cli(prompt) => {
                if self.host.turn_open() {
                    self.queue.pend(prompt);
                } else {
                    self.open_wake(prompt);
                }
            }
            QueueObservation::Queued(Some(first_listed)) => self.host.note_prompt(&first_listed),
            QueueObservation::Queued(None) | QueueObservation::Known => {}
        }
    }

    /// A frame, before it is handled: `true` when it waits, or already joined the open turn in a flush, and must not be handled now. `replay`
    /// hands it back to the same handler, which offers it here again.
    pub fn offer(&self, params: &Value, replay: impl FnOnce() + 'static) -> bool {
        let prompt_id =
            is_parent_session_id(&(self.options.parent_session_id)(), params.get("sessionId")).then(|| frame_prompt_id(params)).flatten();
        let waiting = prompt_id.and_then(|prompt_id| self.queue.waiting(prompt_id));
        // `Some` when the frame is the waiting prompt's own end.
        let ends = waiting.as_ref().filter(|wake| {
            let field = |key: &str| params.get("update").and_then(|update| update.get(key)).and_then(Value::as_str);
            field("sessionUpdate") == Some("turn_completed") && field("prompt_id") == Some(&wake.prompt.prompt_id)
        });
        if let Some(wake) = ends {
            wake.finished.set(true);
        }
        if !self.held.borrow().is_empty() || waiting.as_ref().is_some_and(|wake| !wake.merged.get()) {
            self.held.borrow_mut().push(Box::new(replay));
            if self.held.borrow().len() > HELD_FRAMES_MAX {
                self.merge("more frames than a hold keeps");
            }
            return true;
        }
        if let Some(wake) = ends {
            // Its end, while its frames join the open turn: nothing is left to give a turn of its own.
            self.queue.drop_pending(&wake.prompt.prompt_id);
        }
        false
    }

    /// The open turn settled: the next waiting CLI prompt gets its turn.
    pub fn turn_settled(&self) {
        match self.queue.take_pending() {
            Some(next) => self.open_wake(next),
            None => self.release(),
        }
    }

    /// About to send `session/cancel`: the newest waiting CLI prompt still running is the one the CLI runs, so the cancel ends IT: it gets no
    /// turn (opened after ours settles, it would be an empty turn the cancel's `turn_completed` then settles), and what it streamed joins the
    /// open turn.
    pub fn cancel_ends(&self) {
        let Some(running) = self.queue.newest_running() else { return };
        self.queue.drop_pending(&running.prompt_id);
        self.host.debug(
            "grok: a cancel ended the CLI's own prompt before its turn opened",
            json!({ "promptId": running.prompt_id, "heldFrames": self.held.borrow().len() }),
        );
        self.release();
    }

    /// The held frames can wait no longer: they join the open turn, in order, and the waiting prompts stop holding theirs back. Each still
    /// gets a turn of its own when the open one settles, unless it finished by then.
    pub fn merge(&self, reason: &str) {
        if self.held.borrow().is_empty() {
            return;
        }
        self.debug_join(reason);
        self.queue.merge_all();
        self.release();
    }

    /// TS `drop`: no waiting CLI prompt can get a turn of its own any more. They are forgotten, and every held frame joins the open turn, in
    /// order.
    pub fn drop_waiting(&self, reason: &str) {
        if !self.queue.has_pending() && self.held.borrow().is_empty() {
            return;
        }
        self.debug_join(reason);
        self.queue.clear_pending();
        self.release();
    }

    fn debug_join(&self, reason: &str) {
        let detail = json!({ "promptIds": self.queue.pending_ids(), "heldFrames": self.held.borrow().len() });
        self.host.debug(&format!("grok: {reason}; the frames held for a waiting prompt join the open turn"), detail);
    }

    /// Every held frame through the gate again, in arrival order.
    fn release(&self) {
        let frames = self.held.take();
        for replay in frames {
            replay();
        }
    }

    /// A turn for the CLI's own prompt. The monitors whose lines it carries are re-armed inside it: the lines arrived just before it, and the
    /// liveness registry's turn-boundary sweep would otherwise read them as silent through it ([`GrokNormalizer::rearm_monitors`]). Then the
    /// frames held for it are handed back.
    fn open_wake(&self, prompt: CliPrompt) {
        self.host.open_turn(&prompt);
        let rearmed = self.normalizer.rearm_monitors(&prompt.monitor_task_ids);
        let names_none = rearmed.is_empty();
        self.host.emit(rearmed);
        if prompt.prompt_id.starts_with(MONITOR_LINE_PROMPT_PREFIX) && names_none {
            // A line's wake with no live monitor to name: the monitor ended first, or the `runningText` format moved. Visible here, not silent.
            self.host.debug(
                "grok: a monitor line's wake names no live monitor",
                json!({ "promptId": prompt.prompt_id, "monitorTaskIds": prompt.monitor_task_ids }),
            );
        }
        self.release();
    }
}
