//! The port's own cases, beside apps/daemon/src/agent-host/session-tools/secret-redaction.test.ts, which is ported whole in
//! `tests/part6/secret_redaction.rs`.
use super::*;
use crate::agent_host::orchestration::testing::{TestHost, TestHostOptions, TestThreadInput, create_test_host};
use orq_agent_host_1::agent_host::services::{Ingestion, IngestionDrainOptions, ThreadStore};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::{LivenessRegistryOptions, create_liveness_registry};
use serde_json::json;

const VALUE: &str = "correct-horse-battery-42";

fn event(thread_id: &str, item_type: &str, data: Value) -> Rc<RuntimeEvent> {
    let event = json!({
        "eventId": "e",
        "threadId": thread_id,
        "createdAt": "2026-10-14T10:00:00.000Z",
        "type": "item.completed",
        "itemId": "i",
        "payload": { "itemType": item_type, "status": "completed", "data": data },
    });
    Rc::new(json::from_value(event).unwrap())
}

fn holding(thread_id: &str, values: &[&str]) -> SessionSecretRedactor {
    let redactor = SessionSecretRedactor::new();
    redactor.remember(thread_id, &values.iter().map(|value| value.to_string()).collect::<Vec<_>>());
    redactor
}

/// The masked value is also in a literal of the protocol: the event's type stays, everything else loses the value.
#[test]
fn a_value_that_spells_a_protocol_literal_does_not_cost_the_event() {
    let redactor = holding("a", &["completed"]);
    let masked = json::to_value(&*redactor.redact_event(event("a", "mcp_tool_call", json!({ "result": "it completed" }))));
    assert_eq!(masked["type"], "item.completed");
    assert_eq!(masked["payload"], json!({ "itemType": "mcp_tool_call", "status": SECRET_REDACTED_TEXT, "data": { "result": format!("it {SECRET_REDACTED_TEXT}") } }));
}

/// Real ingestion with the redactor, delivering to a test host.
fn pipeline() -> (TestHost, Rc<SessionSecretRedactor>, Rc<dyn Ingestion>) {
    let host = create_test_host(TestHostOptions::default());
    let redactor = Rc::new(SessionSecretRedactor::new());
    let orchestrator = host.orchestrator.clone();
    let ingestion = create_ingestion(IngestionOptions {
        secrets: Some(redactor.clone()),
        ..IngestionOptions::new(
            Rc::new(move |thread_id, events| Box::pin(orchestrator.ingestion_sink(thread_id, events))),
            create_liveness_registry(LivenessRegistryOptions::default()),
        )
    });
    (host, redactor, ingestion)
}

fn output_delta(thread_id: &str, delta: &str) -> Rc<RuntimeEvent> {
    let event = json!({
        "eventId": format!("delta-{delta}"),
        "threadId": thread_id,
        "createdAt": "2026-10-14T10:00:00.000Z",
        "type": "content.delta",
        "itemId": "call-tail",
        "turnId": "turn-1",
        "payload": { "streamKind": "command_output", "delta": delta },
    });
    Rc::new(json::from_value(event).unwrap())
}

async fn output_of(host: &TestHost, thread_id: &str) -> String {
    let mut out = String::new();
    for event in host.store.read_all(thread_id).await.unwrap().events {
        if let DomainEventBody::ThreadActivityAppended(appended) = &event.body
            && let Some((_, delta)) = output_key(&appended.activity)
        {
            out.push_str(delta);
        }
    }
    out
}

/// A value cut in two by the provider's chunks is masked as one, and what follows it is written.
#[rt::test]
async fn a_value_split_across_two_output_chunks_is_masked_as_one() {
    let (host, redactor, ingestion) = pipeline();
    let thread_id = host.create_thread(TestThreadInput::default()).await.unwrap();
    redactor.remember(&thread_id, &[VALUE.to_owned()]);
    for delta in ["key: correct-horse", "-battery-42, done"] {
        ingestion.ingest(output_delta(&thread_id, delta)).await.unwrap();
        ingestion.drain(IngestionDrainOptions::default()).await.unwrap();
    }
    host.settle().await.unwrap();
    assert_eq!(output_of(&host, &thread_id).await, format!("key: {SECRET_REDACTED_TEXT}, done"));
    host.stop().await.unwrap();
}
