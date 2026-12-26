//! Test support for the Grok normaliser's tests: a normaliser with counted ids, and runtime events read as their JSON.
use indexmap::IndexSet;
use orq_adapter_grok_1::agent_host::adapters::grok::plan::PlanPathHost;
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::{GrokEventStamp, GrokNormalizer, GrokNormalizerDeps, GrokStopNotes};
use orq_agent_host_ingestion_1::agent_host::ingestion::activities::{RuntimeEventToActivitiesOptions, runtime_event_to_activities};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use rt::json;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The turn the normaliser reads as active; a test moves it between turns.
pub type TurnCursor = Rc<RefCell<Option<String>>>;

pub fn turn_cursor(turn: Option<&str>) -> TurnCursor {
    Rc::new(RefCell::new(turn.map(str::to_owned)))
}

/// A normaliser of thread `thread_id` and session `session_id`; no turn is opened yet.
pub fn grok_normalizer(thread_id: &str, session_id: &str, turn: TurnCursor) -> GrokNormalizer {
    let counter = Rc::new(Cell::new(0));
    let next = move || {
        counter.set(counter.get() + 1);
        counter.get()
    };
    let (stamps, uuids) = (next.clone(), next);
    let deps = GrokNormalizerDeps {
        thread_id: thread_id.to_owned(),
        stamp: Rc::new(move || {
            let n = stamps();
            GrokEventStamp { event_id: format!("e{n}"), created_at: format!("2026-09-24T09:{:02}:{:02}.000Z", n / 60 % 60, n % 60) }
        }),
        uuid: Rc::new(move || format!("u{}", uuids())),
        active_turn_id: Rc::new(move || turn.borrow().clone()),
        plan_host: PlanPathHost { platform: "linux".to_owned(), env: [("GROK_HOME".to_owned(), "~/home".to_owned())].into_iter().collect() },
        launch_nonce: "launch-1".to_owned(),
        known_goal: None,
        now: None,
        debug: None,
    };
    GrokNormalizer::new(deps, session_id)
}

/// `stopBackgroundTasks()`.
pub fn stop(grok: &GrokNormalizer) -> Vec<RuntimeEvent> {
    grok.stop_background_tasks(GrokStopNotes::default())
}

/// `{ ...base, ...overrides }`.
pub fn with(mut base: Value, overrides: Value) -> Value {
    json::spread(base.as_object_mut().unwrap(), &overrides);
    base
}

/// The events of type `kind`, as JSON.
pub fn only(events: &[RuntimeEvent], kind: &str) -> Vec<Value> {
    events.iter().map(json::to_value).filter(|event| event["type"] == kind).collect()
}

/// The `task.*` rows, as JSON.
pub fn agent_rows(events: &[RuntimeEvent]) -> Vec<Value> {
    events.iter().map(json::to_value).filter(|event| event["type"].as_str().unwrap().starts_with("task.")).collect()
}

/// The `item.*` rows of one item.
pub fn item_rows<'a>(events: &'a [RuntimeEvent], item_id: &str) -> Vec<&'a RuntimeEvent> {
    events.iter().filter(|event| event.item_id.as_deref() == Some(item_id) && json::to_value(event)["type"].as_str().unwrap().starts_with("item.")).collect()
}

/// The `item.completed` row of one item.
pub fn completed_item<'a>(events: &'a [RuntimeEvent], item_id: &str) -> &'a RuntimeEvent {
    events.iter().find(|event| event.item_id.as_deref() == Some(item_id) && event.as_item_completed().is_some()).expect("the call completes")
}

/// Each row's values at the dotted `paths`, `null` where absent.
pub fn table<'a>(rows: impl IntoIterator<Item = &'a Value>, paths: &[&str]) -> Value {
    let cell = |row: &Value, path: &str| row.pointer(&format!("/{}", path.replace('.', "/"))).cloned().unwrap_or_default();
    rows.into_iter().map(|row| paths.iter().map(|path| cell(row, path)).collect::<Value>()).collect()
}

/// `[type, taskId-or-itemId, status]` of every row.
pub fn statuses<'a>(rows: impl IntoIterator<Item = &'a Value>) -> Value {
    let id = |row: &'a Value| if row["payload"]["taskId"].is_null() { &row["itemId"] } else { &row["payload"]["taskId"] };
    rows.into_iter().map(|row| json!([row["type"], id(row), row["payload"]["status"]])).collect()
}

/// The payload of the first activity `event` becomes on a host with these session tools registered.
pub fn activity_payload(event: &RuntimeEvent, session_tools: &[&str]) -> Value {
    let names: IndexSet<String> = session_tools.iter().map(|name| (*name).to_owned()).collect();
    let options = RuntimeEventToActivitiesOptions { session_tool_names: Some(&names), ..Default::default() };
    runtime_event_to_activities(event, options).swap_remove(0).payload
}
