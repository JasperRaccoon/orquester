//! What the normaliser's test files share: a normaliser, a frame through it, and a draft read as the JSON TS asserts on.
use super::normalise::{CodexNormaliser, CodexNormaliserOptions, RuntimeEventDraft};
use rt::testing::{fixture, fixture_path};
use serde_json::{Value, json};
use std::rc::Rc;

/// The parent's provider thread in the collab-child tests, and its child.
pub const PARENT: &str = "parent-thread";
pub const CHILD: &str = "child-thread";
pub const CHILD_PATH: &str = "/root/explorer";

/// `new CodexNormaliser({ usage: new CodexUsageTracker() })`.
pub fn normaliser() -> CodexNormaliser {
    CodexNormaliser::new(CodexNormaliserOptions::default())
}

/// The same, whose own thread is [`PARENT`].
pub fn parent_normaliser() -> CodexNormaliser {
    CodexNormaliser::new(CodexNormaliserOptions { own_thread_id: Some(Rc::new(|| Some(PARENT.to_owned()))), ..Default::default() })
}

pub fn notify(normaliser: &CodexNormaliser, method: &str, params: &Value) -> Vec<RuntimeEventDraft> {
    normaliser.notification(method, params).unwrap_or_else(|error| panic!("{method}: {error}"))
}

/// The draft's `type`.
pub fn type_of(draft: &RuntimeEventDraft) -> String {
    draft.event_type().to_string()
}

/// Every draft's `type`.
pub fn types(drafts: &[RuntimeEventDraft]) -> Vec<String> {
    drafts.iter().map(type_of).collect()
}

/// The draft's `payload`; a member TS leaves absent reads `null` (or `get(…)` `None`).
pub fn payload(draft: &RuntimeEventDraft) -> Value {
    let body = serde_json::to_value(&draft.body).expect("a draft serialises");
    body["payload"].clone()
}

/// The first draft of this `type`.
pub fn find<'a>(drafts: &'a [RuntimeEventDraft], r#type: &str) -> Option<&'a RuntimeEventDraft> {
    drafts.iter().find(|draft| type_of(draft) == r#type)
}

/// The item id of the first draft of this `type`.
pub fn item_id_of(drafts: &[RuntimeEventDraft], r#type: &str) -> String {
    find(drafts, r#type).and_then(|draft| draft.item_id.clone()).unwrap_or_else(|| panic!("no {type} with an item id"))
}

/// A `Turn` as `turn/started` and `turn/completed` carry it.
pub fn turn(id: &str, status: &str) -> Value {
    json!({
        "id": id, "items": [], "itemsView": "notLoaded", "status": status, "error": null, "startedAt": 0, "completedAt": null,
        "durationMs": null,
    })
}

/// An `agentMessage` item, as `item/*` and `thread/turns/list` carry it.
pub fn agent_message_item(id: &str, text: &str, phase: Option<&str>) -> Value {
    json!({ "type": "agentMessage", "id": id, "text": text, "phase": phase, "memoryCitation": null, "delivery": null, "questions": null })
}

/// A `commandExecution` item.
pub fn command_item(id: &str, status: &str, aggregated_output: Option<&str>) -> Value {
    let completed = status == "completed";
    json!({
        "type": "commandExecution", "id": id, "pluginId": null, "scriptPath": null, "command": "pnpm test", "cwd": "/w/p", "processId": null,
        "source": "agent", "status": status, "commandActions": [], "aggregatedOutput": aggregated_output,
        "exitCode": completed.then_some(0), "durationMs": completed.then_some(5),
    })
}

/// The lines of a capture: `{t, dir, frame}` each.
pub fn read_fixture(name: &str) -> Vec<Value> {
    let lines = fixture(&format!("codex/{name}"));
    lines.lines().filter(|line| !line.trim().is_empty()).map(|line| rt::json::parse(line).expect("a capture line is JSON")).collect()
}

/// Every capture's file name, sorted.
pub fn fixture_names() -> Vec<String> {
    let mut names = rt::fs::sync::readdir(&fixture_path("codex")).expect("the captures are there");
    names.retain(|name| name.ends_with(".ndjson"));
    names.sort();
    names
}

/// A capture's notifications, the normaliser's input: `(method, params)`. A frame with an id is a request or a reply.
pub fn notifications(name: &str) -> Vec<(String, Value)> {
    let received = read_fixture(name).into_iter().filter(|line| line["dir"] == "recv" && line["frame"].is_object());
    received
        .filter(|line| line["frame"]["method"].is_string() && line["frame"]["id"].is_null())
        .map(|line| (line["frame"]["method"].as_str().unwrap_or_default().to_owned(), line["frame"]["params"].clone()))
        .collect()
}
