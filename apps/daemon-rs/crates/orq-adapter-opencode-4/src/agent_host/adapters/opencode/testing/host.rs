//! Port of apps/daemon/src/agent-host/adapters/opencode/testing/host.ts
//!
//! OpenCode adapter, test support: runtime events through the host's REAL ingestion and fold, the seams every reader of a thread sits behind
//! (the GUI's snapshot, the host's `GET …/items/:itemId` and its streamed-output join, the MCP's transcript and `read_tool_output`).
use orq_agent_host_1::agent_host::services::{Ingestion, IngestionDrainOptions};
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{FakeClock, RecordingLiveness, RecordingSink, counter_id_gen};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, AgentAdapterId, DomainEvent, DomainEventBase, ModelSelection, RuntimeEvent, RuntimeMode, ThreadCreatedPayload, ThreadFoldState,
    apply_domain_event, create_empty_thread_state,
};
use rt::Result;
use std::rc::Rc;

/// The thread every helper here writes, as the adapter tests name it.
pub const HOST_THREAD_ID: &str = "thread-1";

/// The host's own first line of an OpenCode thread: ingestion never writes it.
fn created() -> DomainEvent {
    let base = DomainEventBase {
        seq: 1,
        event_id: "created".to_owned(),
        thread_id: HOST_THREAD_ID.to_owned(),
        occurred_at: "2026-09-21T09:59:00.000Z".to_owned(),
        ..DomainEventBase::default()
    };
    let payload = ThreadCreatedPayload {
        project_path: "/repo".to_owned(),
        cwd: "/repo".to_owned(),
        title: "New thread".to_owned(),
        adapter: AgentAdapterId::Opencode,
        ref_id: "opencode".to_owned(),
        account_id: String::new(),
        home: AccountHomeKind::System,
        model_selection: ModelSelection { model: "openrouter/google/gemini-3.1-flash-lite".to_owned(), ..ModelSelection::default() },
        runtime_mode: RuntimeMode::ApprovalRequired,
        lineage: None,
        profile_id: None,
        profile_revision: None,
        box_id: None,
        origin: rt::Origin::new(),
    };
    DomainEvent::new(base, payload)
}

/// One thread's ingestion, driven step by step, and the log it writes. Made by [`create_host_ingestion`].
pub struct HostIngestion {
    clock: Rc<FakeClock>,
    sink: Rc<RecordingSink>,
    ingestion: Rc<dyn Ingestion>,
}

impl HostIngestion {
    /// Ingest `events` in order, as the session emits them, then move the ingestion clock past the buffer's 250 ms flush and wait for what
    /// it writes, so a step that streamed text or output has written its rows.
    pub async fn ingest(&self, events: &[RuntimeEvent]) -> Result<()> {
        for event in events {
            self.ingestion.ingest(Rc::new(event.clone())).await?;
        }
        self.clock.advance(300);
        self.ingestion.drain(IngestionDrainOptions::default()).await
    }

    /// The log so far: the host's `thread.created`, then every line ingestion appended, sequenced.
    pub fn log(&self) -> Vec<DomainEvent> {
        let mut log = vec![created()];
        for mut event in self.sink.events() {
            event.seq = log.len() as i64 + 1;
            log.push(event);
        }
        log
    }

    /// The thread that log folds to, by the real fold.
    pub fn fold(&self) -> ThreadFoldState {
        self.log().iter().fold(create_empty_thread_state(), apply_domain_event)
    }
}

/// A new thread's.
pub fn create_host_ingestion() -> HostIngestion {
    let (clock, sink) = (FakeClock::new(None), RecordingSink::new());
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(clock.clone()),
        id_gen: Some(counter_id_gen(None)),
        ..IngestionOptions::new(sink.sink(), Rc::new(RecordingLiveness))
    });
    HostIngestion { clock, sink, ingestion }
}
