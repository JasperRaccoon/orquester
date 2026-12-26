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
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use indexmap::IndexSet;
use std::rc::Rc;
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

/// Folds the capture `file`. Events are stamped at the capture's own recorded times (`t`, ms since the CLI was spawned) from 2026-09-25T12:00Z, so a
/// clock that follows `created_at` sees the real gaps.
pub fn drive_capture(file: &str, options: DriveCaptureOptions) -> DrivenCapture {
    todo!()
}
