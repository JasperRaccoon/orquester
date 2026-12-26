//! What the store's test files share: a clock, ids, and the events they append.
use super::{AgentThreadStore, ThreadStoreOptions, create_thread_store};
use orq_agent_host_1::agent_host::services::{AppendInput, AppendResult, AppendableDomainEvent, Clock, IdGen, LoadHeadOptions};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AttachmentRef, DomainEvent, DomainEventBody, ThreadHead};
use rt::date::Date;
use rt::fs::sync;
use rt::json::{self, Value};
use rt::testing::TempDir;
use rt::{Error, time};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

struct FixedClock(&'static str);
impl Clock for FixedClock {
    fn now(&self) -> Date {
        Date::parse(self.0)
    }
    fn now_iso(&self) -> String {
        self.0.to_owned()
    }
}

#[derive(Default)]
struct CountingIds(Cell<u32>);
impl CountingIds {
    fn next(&self) -> u32 {
        self.0.set(self.0.get() + 1);
        self.0.get()
    }
}
impl IdGen for CountingIds {
    fn event_id(&self) -> String {
        format!("e{}", self.next())
    }
    fn message_id(&self, prefix: &str) -> String {
        format!("{prefix}:{}", self.next())
    }
    /// A real UUID shape is load-bearing: the attachment id pattern requires it.
    fn uuid(&self) -> String {
        format!("00000000-0000-4000-8000-{:012}", self.next())
    }
}

/// `{ rootDir }`.
pub fn default_options(root_dir: &str) -> ThreadStoreOptions {
    ThreadStoreOptions { root_dir: root_dir.to_owned(), ..ThreadStoreOptions::default() }
}
/// `{ rootDir, clock: fixedClock(iso), idGen: countingIds() }`.
pub fn options_at(root_dir: &str, iso: &'static str) -> ThreadStoreOptions {
    ThreadStoreOptions { clock: Some(Rc::new(FixedClock(iso))), id_gen: Some(Rc::new(CountingIds::default())), ..default_options(root_dir) }
}
pub fn options(root_dir: &str) -> ThreadStoreOptions {
    options_at(root_dir, "2026-01-01T00:00:00.000Z")
}
pub fn open(root_dir: &str) -> Rc<dyn AgentThreadStore> {
    create_thread_store(options(root_dir))
}

pub fn thread_dir(root: &TempDir, id: &str) -> String {
    root.join(&format!("threads/{id}"))
}
pub fn events_path_of(root: &TempDir, id: &str) -> String {
    root.join(&format!("threads/{id}/events.ndjson"))
}

/// The sweep reads REAL file mtimes, so its clock has to move relative to now rather than to a fixture date.
pub fn hours_from_now(hours: f64) -> Option<Date> {
    Some(Date::from_ms(time::now_ms() + (hours * 60.0 * 60.0 * 1000.0) as i64))
}

/// An event before its append, as at `second` of the fixture minute.
pub fn event(thread_id: &str, event_id: &str, kind: &str, second: u32, payload: Value) -> AppendableDomainEvent {
    json::from_value(json!({
        "seq": 0, "eventId": event_id, "threadId": thread_id, "type": kind, "payload": payload,
        "occurredAt": format!("2026-01-01T00:00:{second:02}.000Z"), "commandId": null, "causationEventId": null, "metadata": {},
    }))
    .unwrap()
}
pub fn created_payload() -> Value {
    json!({
        "projectPath": "/w/p", "cwd": "/w/p", "title": "New thread", "adapter": "claude", "refId": "claude", "accountId": "acc-1",
        "home": "account", "modelSelection": { "model": "sonnet" }, "runtimeMode": "approval-required",
    })
}
pub fn created(thread_id: &str) -> AppendableDomainEvent {
    event(thread_id, "e-created", "thread.created", 0, created_payload())
}
pub fn say(thread_id: &str, id: &str, text: &str) -> AppendableDomainEvent {
    let payload = json!({ "messageId": id, "role": "user", "text": text, "streaming": false, "turnId": null });
    event(thread_id, &format!("e-{id}"), "thread.message-sent", 1, payload)
}
/// A user message that carries files.
pub fn with_files(thread_id: &str, id: &str, refs: &[&AttachmentRef]) -> AppendableDomainEvent {
    let payload = json!({ "messageId": id, "role": "user", "text": id, "streaming": false, "turnId": null, "attachments": refs });
    event(thread_id, &format!("e-{id}"), "thread.message-sent", 1, payload)
}
pub fn activity(id: &str, summary: &str, payload: Value) -> AppendableDomainEvent {
    let activity = json!({
        "kind": "activity", "id": id, "tone": "tool", "activityKind": "tool.completed", "summary": summary, "payload": payload, "turnId": null,
        "createdAt": "2026-01-01T00:00:01.000Z", "updatedAt": "2026-01-01T00:00:01.000Z",
    });
    event("t1", &format!("e-{id}"), "thread.activity-appended", 1, json!({ "activity": activity }))
}

pub fn appending(thread_id: &str, events: Vec<AppendableDomainEvent>) -> AppendInput {
    AppendInput { thread_id: thread_id.to_owned(), events, receipt: None }
}
pub async fn append(store: &Rc<dyn AgentThreadStore>, thread_id: &str, events: Vec<AppendableDomainEvent>) -> AppendResult {
    store.append(appending(thread_id, events)).await.unwrap()
}
pub async fn head_of(store: &Rc<dyn AgentThreadStore>, thread_id: &str) -> ThreadHead {
    store.load_head(thread_id, LoadHeadOptions::default()).await.unwrap().unwrap_or_else(|| panic!("no head for {thread_id}"))
}

pub fn read(path: &str) -> String {
    sync::read_file_to_string(path).unwrap()
}
pub fn read_json(path: &str) -> Value {
    json::parse(&read(path)).unwrap()
}
pub fn size_of(path: &str) -> i64 {
    sync::stat(path).unwrap().size
}
pub fn seqs(events: &[Rc<DomainEvent>]) -> Vec<i64> {
    events.iter().map(|event| event.seq).collect()
}
/// Each message's id, and any other event's type.
pub fn message_ids(events: &[Rc<DomainEvent>]) -> Vec<String> {
    let name = |event: &Rc<DomainEvent>| match &event.body {
        DomainEventBody::ThreadMessageSent(payload) => payload.message_id.clone(),
        body => body.type_name().to_owned(),
    };
    events.iter().map(name).collect()
}
#[track_caller]
pub fn assert_fails<T>(result: Result<T, Error>, message: &str) {
    let Err(error) = result else { panic!("expected an error with {message:?}") };
    assert!(error.to_string().contains(message), "{error} has no {message:?}");
}
