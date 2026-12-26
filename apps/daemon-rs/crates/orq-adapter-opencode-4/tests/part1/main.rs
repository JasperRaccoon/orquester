//! The OpenCode captures, replayed: `history.test.ts` and `normalize.replay.test.ts`. They read what they assert on as it goes over the wire.
mod history_test;
mod normalize_replay_test;

use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use serde_json::Value;

/// One record of a capture.
struct FixtureRecord {
    kind: String,
    data: Value,
}

impl FixtureRecord {
    /// Whether it is an HTTP exchange of `method` whose path `path` accepts.
    fn is_http(&self, method: &str, path: impl Fn(&str) -> bool) -> bool {
        self.kind == "http" && self.data["method"] == method && path(self.data["path"].as_str().unwrap())
    }
}

/// The records of `test/fixtures/opencode/<name>`.
fn read_fixture(name: &str) -> Vec<FixtureRecord> {
    let text = rt::testing::fixture(&format!("opencode/{name}"));
    let lines = text.split('\n').filter(|line| !line.trim().is_empty());
    let records = lines.map(|line| {
        let mut record = rt::json::parse(line).unwrap();
        FixtureRecord { kind: record["kind"].as_str().unwrap().to_owned(), data: record["data"].take() }
    });
    records.collect()
}

/// The events of one type, as JSON.
fn of_type(events: &[RuntimeEvent], kind: &str) -> Vec<Value> {
    events.iter().map(rt::json::to_value).filter(|event| event["type"] == kind).collect()
}

/// What `at` (`payload.status`, or `turnId`) reads: `null` where TS reads `undefined`, so an explicit null on the wire is told apart.
fn read(event: &Value, at: &str) -> Value {
    let mut value = event;
    for key in at.split('.') {
        match value.get(key) {
            Some(found) => value = found,
            None => return Value::Null,
        }
    }
    if value.is_null() { "an explicit null".into() } else { value.clone() }
}

/// `events.map((event) => [event.a, event.b])`.
fn rows(events: &[Value], fields: &[&str]) -> Value {
    events.iter().map(|event| fields.iter().map(|field| read(event, field)).collect::<Value>()).collect()
}

/// `events.map((event) => event.a)`.
fn column(events: &[Value], field: &str) -> Value {
    events.iter().map(|event| read(event, field)).collect()
}

/// The `type` of each.
fn types(events: &[RuntimeEvent]) -> Vec<String> {
    events.iter().map(|event| read(&rt::json::to_value(event), "type").as_str().unwrap().to_owned()).collect()
}
