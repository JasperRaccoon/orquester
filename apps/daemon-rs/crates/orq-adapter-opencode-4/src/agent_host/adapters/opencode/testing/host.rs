//! Port of apps/daemon/src/agent-host/adapters/opencode/testing/host.ts
//!
//! OpenCode adapter, test support: runtime events through the host's REAL ingestion and fold, the seams every reader of a thread sits behind
//! (the GUI's snapshot, the host's `GET …/items/:itemId` and its streamed-output join, the MCP's transcript and `read_tool_output`).
use orq_agent_host_1::agent_host::services::{Ingestion, IngestionDrainOptions};
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{FakeClock, RecordingLiveness, RecordingSink, appended_log, counter_id_gen, fold_appended};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, RuntimeEvent, ThreadFoldState};
use rt::Result;
use std::rc::Rc;

/// The thread every helper here writes, as the adapter tests name it.
pub const HOST_THREAD_ID: &str = "thread-1";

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
        appended_log(&self.sink.events())
    }

    /// The thread that log folds to, by the real fold.
    pub fn fold(&self) -> ThreadFoldState {
        fold_appended(&self.sink.events())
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
