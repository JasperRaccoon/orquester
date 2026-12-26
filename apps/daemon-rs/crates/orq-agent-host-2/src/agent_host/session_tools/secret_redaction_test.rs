//! Port of apps/daemon/src/agent-host/session-tools/secret-redaction.test.ts
//!
//! So far the redactor's own cases; the four providers' reports through the whole host are not ported yet.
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

fn text(event: &RuntimeEvent) -> String {
    json::stringify(event)
}

fn deep() -> Value {
    (0..100).fold(json!({ "leaf": VALUE }), |inner, _| json!({ "inner": inner }))
}

#[test]
fn masks_a_threads_values_in_that_thread_only_and_returns_untouched_events_as_they_were() {
    let redactor = holding("a", &[VALUE]);
    let leaked = event("a", "command_execution", json!({ "output": format!("x{VALUE}y"), "nested": [VALUE] }));
    let masked = json::to_value(&*redactor.redact_event(leaked.clone()));
    assert_eq!(masked["payload"]["data"], json!({ "output": format!("x{SECRET_REDACTED_TEXT}y"), "nested": [SECRET_REDACTED_TEXT] }));
    assert!(text(&leaked).contains(VALUE), "the input is not mutated");
    let other = event("b", "command_execution", json!({ "output": VALUE }));
    assert!(Rc::ptr_eq(&redactor.redact_event(other.clone()), &other), "another thread's events are not touched");
    let clean = event("a", "command_execution", json!({ "output": "nothing here" }));
    assert!(Rc::ptr_eq(&redactor.redact_event(clean.clone()), &clean));
}

#[test]
fn by_value_masking_outside_mcp_rows_is_for_distinctive_values_only_mcp_rows_mask_any_value() {
    assert!(is_distinctive_secret("hunter22"), "8 characters, two classes");
    assert!(!is_distinctive_secret("password"), "a plain word");
    assert!(is_distinctive_secret("abcdefghijklmnop"), "16 characters of any kind");
    assert!(!is_distinctive_secret("Ab1!"), "too short");
    let redactor = holding("a", &["password", "1234"]);
    let command = event("a", "command_execution", json!({ "output": "enter password 1234" }));
    assert!(Rc::ptr_eq(&redactor.redact_event(command.clone()), &command), "plain words would shred the transcript");
    let masked = text(&redactor.redact_event(event("a", "mcp_tool_call", json!({ "result": "password 1234" }))));
    assert!(!masked.contains("password") && !masked.contains("1234"));
    // Raw frames: only distinctive values by value; the shape strip still applies.
    let line = json!({ "line": "password 1234" });
    assert_eq!(*redactor.redact_frame("a", &line), line);
    let result = json!({ "secretRequest": { "name": "PIN", "outcome": "provided" }, "value": "1234" });
    assert!(!json::stringify(&*redactor.redact_frame("a", &json!({ "text": json::stringify(&result) }))).contains("1234"));
}

/// The masked value is also the literal of a closed field: the field keeps its literal, everything else loses the value.
#[test]
fn a_value_that_spells_a_protocol_literal_does_not_cost_the_event() {
    let redactor = holding("a", &["completed"]);
    let masked = json::to_value(&*redactor.redact_event(event("a", "mcp_tool_call", json!({ "result": "it completed" }))));
    assert_eq!(masked["payload"], json!({ "itemType": "mcp_tool_call", "status": "completed", "data": { "result": format!("it {SECRET_REDACTED_TEXT}") } }));
}

#[test]
fn fails_closed_an_mcp_row_or_a_raw_frame_too_deep_to_check_is_not_kept() {
    let redactor = holding("a", &[VALUE]);
    let mcp = json::to_value(&*redactor.redact_event(event("a", "mcp_tool_call", deep())));
    assert_eq!(mcp["payload"]["data"], SECRET_REDACTED_TEXT);
    assert_eq!(*redactor.redact_frame("a", &deep()), SECRET_REDACTED_TEXT);
    // Without a value to look for, the shape strip still refuses to pass an unwalked tail through.
    assert!(!json::stringify(&*SessionSecretRedactor::new().redact_frame("b", &deep())).contains(VALUE));
}

#[test]
fn fails_closed_for_any_event_of_a_thread_holding_a_value_when_it_is_too_deep_to_check() {
    let masked = json::to_value(&*holding("a", &[VALUE]).redact_event(event("a", "command_execution", deep())));
    assert_eq!(masked["payload"]["itemType"], "command_execution", "identity kept");
    assert_eq!(masked["payload"]["data"], SECRET_REDACTED_TEXT, "nothing nested kept");
    assert!(!json::stringify(&masked).contains(VALUE));
}

#[test]
fn a_pasted_values_stray_spaces_the_trimmed_value_is_masked_too() {
    let redactor = holding("a", &[&format!("  {VALUE}\t")]);
    let echoed = event("a", "command_execution", json!({ "output": format!("export K={VALUE}") }));
    assert!(!text(&redactor.redact_event(echoed)).contains(VALUE));
}

#[test]
fn a_raw_frame_loses_a_request_secret_results_value_by_shape_alone() {
    let content = json!({ "secretRequest": { "name": "K", "outcome": "provided" }, "value": VALUE });
    let frame = json!({ "method": "item/completed", "params": { "item": { "result": { "structuredContent": content } } } });
    assert!(!json::stringify(&*SessionSecretRedactor::new().redact_frame("a", &frame)).contains(VALUE));
}

#[test]
fn a_forks_child_is_masked_with_its_parents_values_read_live_never_given_them() {
    let redactor = holding("parent", &[VALUE]);
    redactor.link("child", "parent");
    redactor.link("grandchild", "child");
    let said = |thread_id: &str| event(thread_id, "assistant_message", json!({ "text": format!("the key is {VALUE}") }));
    for thread_id in ["child", "grandchild"] {
        assert!(!text(&redactor.redact_event(said(thread_id))).contains(VALUE), "{thread_id}");
    }
    // A sibling, and a link onto itself, change nothing.
    assert!(text(&redactor.redact_event(said("other"))).contains(VALUE));
    redactor.link("parent", "parent");
    redactor.link("parent", "grandchild"); // a cycle: the walk still ends
    assert!(!text(&redactor.redact_event(said("parent"))).contains(VALUE));
    // A forgotten child loses its link with the rest.
    redactor.forget("child");
    assert!(text(&redactor.redact_event(said("child"))).contains(VALUE));
}

#[test]
fn an_mcp_apps_call_through_groks_use_tool_is_an_mcp_row_any_value_masked_its_snapshot_and_proxied_answers_too() {
    let redactor = holding("a", &["1234", VALUE]);
    let grok_app = event(
        "a",
        "dynamic_tool_call",
        json!({
            "vendorTool": "use_tool",
            "rawInput": { "variant": "UseTool", "tool_name": "apps__show_widget", "tool_input": { "pin": "1234" } },
            "rawOutput": { "type": "MCP", "server_name": "apps", "tool_name": "show_widget", "output": { "OkayOutput": format!("pin 1234 {VALUE}") } },
        }),
    );
    let masked = text(&redactor.redact_event(grok_app));
    assert!(!masked.contains("1234") && !masked.contains(VALUE));
    // The snapshot document: distinctive values only, as a raw frame.
    assert_eq!(redactor.mask_text("a", &format!("<p>{VALUE}</p><p>1234</p>")), format!("<p>{SECRET_REDACTED_TEXT}</p><p>1234</p>"));
    // A proxied answer bound for the app: as an MCP row.
    let answer = |text: &str| json!({ "content": [{ "type": "text", "text": text }] });
    assert_eq!(redactor.mask_value("a", answer("pin 1234")), answer(&format!("pin {SECRET_REDACTED_TEXT}")));
    assert_eq!(redactor.mask_value("b", answer("pin 1234")), answer("pin 1234"));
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

#[rt::test]
async fn persists_a_held_stream_tail_before_the_host_stops_an_ordinary_drain_leaves_it_held() {
    let (host, redactor, ingestion) = pipeline();
    let thread_id = host.create_thread(TestThreadInput::default()).await.unwrap();
    redactor.remember(&thread_id, &[VALUE.to_owned()]);
    let draining = ingestion.clone();
    host.ingestion.drain.set(Rc::new(move |options| draining.drain(options)));
    ingestion.ingest(output_delta(&thread_id, "end correct-")).await.unwrap();
    host.orchestrator.drain().await.unwrap();
    assert_eq!(output_of(&host, &thread_id).await, "end ");
    host.stop().await.unwrap();
    assert_eq!(output_of(&host, &thread_id).await, "end correct-", "the durable log keeps the tail when no more chunks can arrive");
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
