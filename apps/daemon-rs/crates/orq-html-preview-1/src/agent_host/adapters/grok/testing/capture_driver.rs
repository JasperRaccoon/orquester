//! Port of apps/daemon/src/agent-host/adapters/grok/testing/capture-driver.ts
//!
//! Test support: fold one recorded capture through the REAL normaliser, with turns opened and settled the way the session does it (`session.rs`), so a
//! replay test sees every row on the turn the adapter would put it on.
//!
//! - A `session/prompt` the harness sent opens a turn; its RPC result settles it (the richest source, as the session's `track_prompt` does).
//! - A prompt the CLI started on its own, a wake, runs through the session's OWN coordinator (`prompt_queue.rs`, `GrokWakes`): the same rule tells it
//!   apart, the same gate holds the frames that wait for its turn (every frame after the first one naming it, in order, bounded, never dropped), and
//!   the same code opens its turn, re-arms the monitors it carries lines of and hands the frames back; that prompt's `turn_completed` settles it
//!   (fixtures README observation 40). A Stop is the session's cancel rule, and the capture's end is its exit: whatever still waits joins the open turn.
//! - A harness `note` is handed to `at_note`, which is how a test plays the user's part at the recorded moment (a Stop, say).
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::xai::{XAI_EXTENSION_NOTIFICATIONS, xai_method_spellings};
use super::super::fixtures::{CaptureDirection, CaptureEntry, read_capture};
use indexmap::IndexSet;
use orq_adapter_grok_1::agent_host::adapters::grok::plan::PlanPathHost;
use orq_adapter_grok_1::agent_host::adapters::grok::usage::parse_xai_usage;
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::{GrokNormalizer, GrokTurnOutcome};
use orq_adapter_grok_2::agent_host::adapters::grok::normalizer_state::{GrokEventStamp, GrokNormalizerDeps};
use orq_adapter_grok_3::agent_host::adapters::grok::prompt_queue::{CliPrompt, GrokWakes, WakeHost, WakeOptions, is_parent_session_id};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, RuntimeEventBody, TurnStartedPayload};
use rt::{Env, date};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

/// Every private-channel method a session routes to `handle_xai_notification`.
pub static XAI_ROUTED_METHODS: LazyLock<IndexSet<String>> = LazyLock::new(|| {
    let methods = XAI_EXTENSION_NOTIFICATIONS;
    [
        methods.session_notification,
        methods.session_update,
        methods.task_backgrounded,
        methods.task_completed,
        methods.monitor_event,
        methods.scheduled_task_created,
        methods.scheduled_task_fired,
        methods.scheduled_task_deleted,
    ]
    .into_iter()
    .flat_map(xai_method_spellings)
    .collect()
});

/// What a test can do at a recorded harness note.
pub trait DriverControl {
    /// Settle the open turn as the session's `interrupt` does (a Stop); answers the rows it made, which the drive has not recorded.
    fn interrupt(&self) -> Vec<RuntimeEvent>;
}

/// [`DriveCaptureOptions::at_note`]: `(note, control)` → the rows to record there.
pub type AtNote = Rc<dyn Fn(&str, &dyn DriverControl) -> Vec<RuntimeEvent>>;

/// Options of [`drive_capture`].
#[derive(Clone, Default)]
pub struct DriveCaptureOptions {
    pub at_note: Option<AtNote>,
    pub context_window: Option<i64>,
}

/// What a drive produced.
#[derive(Clone, Debug, PartialEq)]
pub struct DrivenCapture {
    pub events: Vec<RuntimeEvent>,
    /// Every turn the drive opened, in order: `turn-N` for a prompt, `wake-N` for the CLI's own.
    pub turns: Vec<String>,
    /// The parent ACP session the capture's `session/new` answered.
    pub session_id: String,
}

/// Events are stamped at the capture's own recorded times from this origin (2026-09-25T12:00:00Z), so a clock that follows `created_at` (the
/// liveness registry's) sees the real gaps: a monitor's line before the wake it caused, ten seconds between heartbeats.
const CAPTURE_EPOCH_MS: i64 = 1_790_337_600_000;

/// The counter and the clock the normaliser's stamps read.
#[derive(Default)]
struct Stamps {
    counter: Cell<i64>,
    /// The recorded time of the frame being folded: every event it produces is stamped with it.
    now: Cell<i64>,
    current: RefCell<Option<String>>,
}
impl Stamps {
    fn next(&self) -> i64 {
        self.counter.set(self.counter.get() + 1);
        self.counter.get()
    }
    fn at(&self) -> i64 {
        CAPTURE_EPOCH_MS + self.now.get()
    }
}

/// One drive.
struct Drive {
    stamps: Rc<Stamps>,
    grok: Rc<GrokNormalizer>,
    wakes: GrokWakes,
    events: RefCell<Vec<RuntimeEvent>>,
    turns: RefCell<Vec<String>>,
    /// The turn of each `session/prompt`, by its frame's id.
    prompt_turns: RefCell<Vec<(Option<Value>, String)>>,
    wake_prompt_id: RefCell<Option<String>>,
    session_id: RefCell<String>,
    wake_count: Cell<i64>,
    prompts: Cell<i64>,
}

/// The drive as its wakes' host.
struct DriveWakeHost(Weak<Drive>);
impl DriveWakeHost {
    fn drive(&self) -> Rc<Drive> {
        self.0.upgrade().expect("a drive outlives its frames")
    }
}
impl WakeHost for DriveWakeHost {
    fn turn_open(&self) -> bool {
        self.drive().current().is_some()
    }
    fn open_turn(&self, prompt: &CliPrompt) {
        let drive = self.drive();
        drive.wake_count.set(drive.wake_count.get() + 1);
        drive.wake_prompt_id.replace(Some(prompt.prompt_id.clone()));
        drive.open(format!("wake-{}", drive.wake_count.get()));
    }
    fn emit(&self, events: Vec<RuntimeEvent>) {
        self.drive().record(events);
    }
    fn note_prompt(&self, _prompt_id: &str) {}
    fn debug(&self, _message: &str, _detail: Value) {}
}

impl Drive {
    fn new(options: &DriveCaptureOptions) -> Rc<Self> {
        let stamps = Rc::new(Stamps::default());
        let grok = Rc::new(GrokNormalizer::new(
            GrokNormalizerDeps {
                thread_id: "thread-1".to_owned(),
                stamp: {
                    let stamps = stamps.clone();
                    Rc::new(move || GrokEventStamp { event_id: format!("e{}", stamps.next()), created_at: date::iso(stamps.at()) })
                },
                uuid: {
                    let stamps = stamps.clone();
                    Rc::new(move || format!("u{}", stamps.next()))
                },
                active_turn_id: {
                    let stamps = stamps.clone();
                    Rc::new(move || stamps.current.borrow().clone())
                },
                plan_host: PlanPathHost {
                    platform: "linux".to_owned(),
                    env: Env::from([("GROK_HOME".to_owned(), "~/daemon/agent-accounts/grok/<account-id>/home".to_owned())]),
                },
                launch_nonce: "capture".to_owned(),
                known_goal: None,
                // The recorded time, as the stamps: the goal tracker's progress throttle then sees the capture's own pacing, never the test's.
                now: Some({
                    let stamps = stamps.clone();
                    Rc::new(move || stamps.at())
                }),
                debug: None,
            },
            "pending",
        ));
        grok.set_context_window(options.context_window);
        Rc::new_cyclic(|me: &Weak<Self>| {
            let parent = me.clone();
            let parent_session_id = Rc::new(move || parent.upgrade().map(|drive| drive.session_id()).unwrap_or_default());
            Self {
                stamps,
                wakes: GrokWakes::new(grok.clone(), Rc::new(DriveWakeHost(me.clone())), WakeOptions { parent_session_id }),
                grok,
                events: RefCell::default(),
                turns: RefCell::default(),
                prompt_turns: RefCell::default(),
                wake_prompt_id: RefCell::default(),
                session_id: RefCell::default(),
                wake_count: Cell::default(),
                prompts: Cell::default(),
            }
        })
    }

    fn current(&self) -> Option<String> {
        self.stamps.current.borrow().clone()
    }
    fn session_id(&self) -> String {
        self.session_id.borrow().clone()
    }
    fn is_parent(&self, params: Option<&Value>) -> bool {
        is_parent_session_id(&self.session_id(), params.and_then(|params| params.get("sessionId")))
    }
    fn record(&self, events: Vec<RuntimeEvent>) {
        self.events.borrow_mut().extend(events);
    }

    fn open(&self, id: String) {
        self.stamps.current.replace(Some(id.clone()));
        self.turns.borrow_mut().push(id.clone());
        // As the session's `open_turn` does: a bubble no chunk named a prompt for is closed at a prompt's dispatch.
        self.record(self.grok.begin_turn());
        self.record(vec![self.grok.event(RuntimeEventBody::TurnStarted(TurnStartedPayload::default()), Some(&id), None)]);
    }

    fn settle(&self, outcome: &GrokTurnOutcome) {
        let Some(id) = self.current() else { return };
        self.record(self.grok.end_turn());
        self.record(vec![self.grok.turn_completed(&id, outcome, None)]);
        self.stamps.current.take();
        self.wake_prompt_id.take();
        self.wakes.turn_settled();
    }

    fn step(self: &Rc<Self>, entry: &CaptureEntry, at_note: Option<&AtNote>) {
        self.stamps.now.set(self.stamps.now.get().max(entry.t));
        let frame = &entry.frame;
        match entry.dir {
            CaptureDirection::Note => {
                if let Some(at_note) = at_note {
                    let note = frame.as_str().map_or_else(|| frame.to_string(), str::to_owned);
                    let rows = at_note(&note, self);
                    self.record(rows);
                }
            }
            CaptureDirection::Send => {
                if frame.get("method").and_then(Value::as_str) == Some("session/prompt") {
                    if self.current().is_none() {
                        self.prompts.set(self.prompts.get() + 1);
                        self.open(format!("turn-{}", self.prompts.get()));
                    }
                    let owner = self.current().unwrap_or_default();
                    let mut prompt_turns = self.prompt_turns.borrow_mut();
                    prompt_turns.retain(|(id, _)| id.as_ref() != frame.get("id"));
                    prompt_turns.push((frame.get("id").cloned(), owner));
                }
            }
            CaptureDirection::Stderr => {}
            CaptureDirection::Recv => {
                if !frame.is_object() && !frame.is_array() {
                    return;
                }
                let of_result = |key: &str| frame.get("result").and_then(|result| result.get(key)).and_then(Value::as_str);
                if let Some(session_id) = of_result("sessionId")
                    && self.session_id.borrow().is_empty()
                {
                    self.session_id.replace(session_id.to_owned());
                    self.grok.bind_session(session_id);
                }
                if let Some(stop_reason) = of_result("stopReason") {
                    let owner = self.prompt_turns.borrow().iter().find(|(id, _)| id.as_ref() == frame.get("id")).map(|(_, turn)| turn.clone());
                    if owner.is_some() && owner == self.current() {
                        let usage = self.grok.turn_usage();
                        self.settle(&GrokTurnOutcome { stop_reason: Some(stop_reason.to_owned()), usage, ..GrokTurnOutcome::default() });
                    }
                    return;
                }
                self.fold(frame);
            }
        }
    }

    /// One agent frame, through the session's own gate.
    fn fold(self: &Rc<Self>, frame: &Value) {
        let Some(method) = frame.get("method").and_then(Value::as_str) else { return };
        let params = frame.get("params");
        if method == "_x.ai/queue/changed" {
            if self.is_parent(params) {
                self.wakes.queue_changed(params.unwrap_or(&Value::Null));
            }
            return;
        }
        if method != "session/update" && !XAI_ROUTED_METHODS.contains(method) {
            return;
        }
        let (drive, held) = (self.clone(), frame.clone());
        let params_or_null = params.unwrap_or(&Value::Null);
        if self.wakes.offer(params_or_null, move || drive.fold(&held)) {
            return;
        }
        if method == "session/update" {
            self.record(self.grok.handle_session_update(params_or_null));
            return;
        }
        self.record(self.grok.handle_xai_notification(method, params_or_null));
        let update = params.and_then(|params| params.get("update"));
        let field = |key: &str| update.and_then(|update| update.get(key)).and_then(Value::as_str);
        let wake_prompt_id = self.wake_prompt_id.borrow().clone();
        if self.is_parent(params)
            && field("sessionUpdate") == Some("turn_completed")
            && wake_prompt_id.is_some()
            && field("prompt_id") == wake_prompt_id.as_deref()
        {
            self.settle(&GrokTurnOutcome {
                stop_reason: field("stop_reason").map(str::to_owned),
                usage: parse_xai_usage(update.and_then(|update| update.get("usage"))),
                ..GrokTurnOutcome::default()
            });
        }
    }
}

impl DriverControl for Rc<Drive> {
    fn interrupt(&self) -> Vec<RuntimeEvent> {
        let before = self.events.borrow().len();
        // As the session's `interrupt`: the cancel ends the CLI prompt still running, which opens no turn; what it streamed joins this one; the
        // calls it cut close on the turn before it settles.
        self.wakes.cancel_ends();
        self.record(self.grok.cut_turn_calls("Stopped."));
        self.settle(&GrokTurnOutcome {
            stop_reason: Some("cancelled".to_owned()),
            cancellation_category: Some("MidTurnAbort".to_owned()),
            ..GrokTurnOutcome::default()
        });
        self.events.borrow_mut().split_off(before)
    }
}

/// Folds the capture `file`. Events are stamped at the capture's own recorded times (`t`, ms since the CLI was spawned) from 2026-09-25T12:00Z, so a
/// clock that follows `created_at` sees the real gaps.
pub fn drive_capture(file: &str, options: DriveCaptureOptions) -> DrivenCapture {
    let drive = Drive::new(&options);
    for entry in read_capture(file) {
        drive.step(&entry, options.at_note.as_ref());
    }
    // The capture's end is the process's: what still waits joins the open turn.
    drive.wakes.drop_waiting("the capture ended");
    DrivenCapture { events: drive.events.take(), turns: drive.turns.take(), session_id: drive.session_id() }
}
