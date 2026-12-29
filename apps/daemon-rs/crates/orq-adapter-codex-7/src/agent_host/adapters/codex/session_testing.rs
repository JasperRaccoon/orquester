//! Port of apps/daemon/src/agent-host/adapters/codex/session-testing.ts
//!
//! Test support: a [`CodexSession`] over a Codex binary (the scripted mock), its events collected the way the adapter's consumer reads them.
use super::testing::{EventCollector, FakeContext, FakeLog, RawFrame, create_fake_context};
use orq_adapter_codex_4::agent_host::adapters::codex::normalise::RuntimeEventDraft;
use orq_adapter_codex_5::agent_host::adapters::codex::session::{CodexSession, CodexSessionOptions};
use orq_adapters_1::agent_host::adapters::event_queue::AsyncEventQueue;
use orq_agent_host_boxes_1::agent_host::adapter::StoreAttachmentInput;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, RuntimeEvent, RuntimeMode};
use rt::Deferred;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Resolves at the next frame the session logs or event it emits.
#[derive(Clone, Default)]
struct Wire(Rc<RefCell<Deferred<()>>>);
impl Wire {
    fn emit(&self) {
        self.0.replace(Deferred::new()).resolve(());
    }
}

pub struct CodexSessionRig {
    pub session: Rc<CodexSession>,
    pub events: EventCollector,
    pub closed: Rc<Cell<bool>>,
    pub logs: Rc<RefCell<Vec<FakeLog>>>,
    /// Every frame the session logged, both directions, in the order it read or wrote them.
    pub raw_frames: Rc<RefCell<Vec<RawFrame>>>,
    /// What the session handed `store_attachment`, which answers `stored_id`: the thread and the attachment.
    pub stored: Rc<RefCell<Vec<(String, StoreAttachmentInput)>>>,
    wire: Wire,
    queue: Rc<AsyncEventQueue<RuntimeEvent>>,
    stopped: Cell<bool>,
}

/// Without a `stored_id` the context stores no attachments. `overrides` is TS's `Partial<CodexSessionOptions>`; the caller stops the rig and removes
/// the mock.
pub fn codex_session_rig(bin: &str, stored_id: Option<&'static str>, overrides: impl FnOnce(&mut CodexSessionOptions)) -> CodexSessionRig {
    let stored = Rc::new(RefCell::new(Vec::new()));
    let FakeContext { mut context, logs, raw_frames, .. } = create_fake_context(|context| {
        if let Some(stored_id) = stored_id {
            let stored = stored.clone();
            context.store_attachment = Some(Rc::new(move |thread_id, input| {
                stored.borrow_mut().push((thread_id.to_owned(), input));
                Box::pin(async move { Ok(stored_id.to_owned()) })
            }));
        }
    });
    let wire = Wire::default();
    let (log_raw_frame, on_frame) = (context.log_raw_frame.clone(), wire.clone());
    context.log_raw_frame = Rc::new(move |thread_id, frame| {
        log_raw_frame(thread_id, frame);
        on_frame.emit();
    });
    let queue = Rc::new(AsyncEventQueue::<RuntimeEvent>::default());
    let on_event = wire.clone();
    let events = EventCollector::new(queue.clone(), Some(Rc::new(move || on_event.emit())));
    let closed = Rc::new(Cell::new(false));
    let on_closed = closed.clone();
    let env = |name, fallback: &str| (String::from(name), rt::env::get(name).unwrap_or_else(|| fallback.to_owned()));
    let mut options = CodexSessionOptions {
        context,
        thread_id: "thread-1".to_owned(),
        cwd: rt::process::cwd().unwrap(),
        codex_home: None,
        bin: bin.to_owned(),
        env: [env("PATH", ""), env("HOME", "/tmp")].into_iter().collect(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        model_selection: ModelSelection { model: "gpt-5.5".to_owned(), ..Default::default() },
        auto_compact: None,
        resume_cursor: None,
        require_resume: false,
        known_goal: None,
        carry_goal: false,
        emit: {
            let (queue, seq) = (queue.clone(), Cell::new(0));
            Rc::new(move |draft: RuntimeEventDraft| {
                seq.set(seq.get() + 1);
                queue.push(draft.stamp(format!("ev-{}", seq.get()), "thread-1".to_owned(), "2026-09-21T00:00:00.000Z".to_owned()));
            })
        },
        on_closed: Rc::new(move |_| on_closed.set(true)),
        session_tools: None,
        denied_mcp_servers: Vec::new(),
        app_context: None,
        mcp_app_snapshots: None,
        profile: None,
        box_: None,
    };
    overrides(&mut options);
    CodexSessionRig { session: CodexSession::new(options), events, closed, logs, raw_frames, stored, wire, queue, stopped: Cell::new(false) }
}

impl CodexSessionRig {
    pub async fn wait_for_wire(&self, predicate: impl Fn() -> bool) {
        loop {
            let next = self.wire.0.borrow().promise();
            if predicate() {
                return;
            }
            next.await;
        }
    }
    pub async fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.session.stop().await;
        self.queue.close();
    }
}
