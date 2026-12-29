//! Port of apps/daemon/src/agent-host/adapters/codex/fold-testing.ts
//!
//! Codex adapter, test support: normaliser drafts through the host's REAL ingestion and fold, the seams every reader of a thread sits
//! behind (the GUI's snapshot, the host's `GET …/items/:itemId` and its streamed-output join, the MCP's transcript).
use super::normalise::RuntimeEventDraft;
use orq_agent_host_1::agent_host::services::IngestionDrainOptions;
use orq_agent_host_boxes_1::agent_host::adapter::Clock;
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{FakeClock, RecordingLiveness, RecordingSink, appended_log, counter_id_gen};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, ThreadFoldState, apply_domain_event, create_empty_thread_state};
use rt::Result;
use std::rc::Rc;

const FOLD_TESTING_THREAD_ID: &str = "thread-1";

/// Ingest `steps` in order, as the session emits them, and answer the log they write: the host's `thread.created` first, then everything
/// ingestion appended, sequenced as the store sequences it. After each step ingestion drains buffered output, so a step that streams output
/// writes its own `tool.output` row.
pub async fn ingest_codex_drafts(steps: &[Vec<RuntimeEventDraft>]) -> Result<Vec<DomainEvent>> {
    let clock = FakeClock::new(None);
    let sink = RecordingSink::new();
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(clock.clone()),
        id_gen: Some(counter_id_gen(None)),
        ..IngestionOptions::new(sink.sink(), Rc::new(RecordingLiveness))
    });
    let mut seq = 0;
    for step in steps {
        for draft in step {
            seq += 1;
            let event = draft.clone().stamp(format!("re-{seq}"), FOLD_TESTING_THREAD_ID.to_owned(), clock.now_iso());
            ingestion.ingest(Rc::new(event)).await?;
        }
        clock.advance(300);
        ingestion.drain(IngestionDrainOptions::default()).await?;
    }
    ingestion.drain(IngestionDrainOptions::default()).await?;
    Ok(appended_log(&sink.events()))
}

/// The thread the log folds to, by the real fold.
pub fn fold_codex_log(events: &[DomainEvent]) -> ThreadFoldState {
    events.iter().fold(create_empty_thread_state(), apply_domain_event)
}
