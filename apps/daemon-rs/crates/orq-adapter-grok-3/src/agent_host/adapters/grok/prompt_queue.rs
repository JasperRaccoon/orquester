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
use serde_json::Value;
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
        self.queue.cli.borrow().contains(prompt_id)
    }

    /// Whether the prompt the CLI runs now is one of its own still waiting for a turn: it runs one prompt at a time, so a waiting prompt that
    /// has not finished is the one running (fixture 20's window, while ours settles).
    pub fn waiting_prompt_runs(&self) -> bool {
        todo!()
    }

    /// One `_x.ai/queue/changed` of the parent session.
    pub fn queue_changed(&self, params: &Value) {
        todo!()
    }

    /// A frame, before it is handled: `true` when it waits, or already joined the open turn in a flush, and must not be handled now. `replay`
    /// hands it back to the same handler, which offers it here again.
    pub fn offer(&self, params: &Value, replay: impl FnOnce() + 'static) -> bool {
        todo!()
    }

    /// The open turn settled: the next waiting CLI prompt gets its turn.
    pub fn turn_settled(&self) {
        todo!()
    }

    /// About to send `session/cancel`: the newest waiting CLI prompt still running is the one the CLI runs, so the cancel ends IT: it gets no
    /// turn (opened after ours settles, it would be an empty turn the cancel's `turn_completed` then settles), and what it streamed joins the
    /// open turn.
    pub fn cancel_ends(&self) {
        todo!()
    }

    /// The held frames can wait no longer: they join the open turn, in order, and the waiting prompts stop holding theirs back. Each still
    /// gets a turn of its own when the open one settles, unless it finished by then.
    pub fn merge(&self, reason: &str) {
        todo!()
    }

    /// TS `drop`: no waiting CLI prompt can get a turn of its own any more. They are forgotten, and every held frame joins the open turn, in
    /// order.
    pub fn drop_waiting(&self, reason: &str) {
        todo!()
    }
}
