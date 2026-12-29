//! Port of apps/daemon/src/agent-host/store/replay-cursors.test.ts
//!
//! A reconnect's `read_tail(after)` reads `events.ndjson` from line `after + 1` when this process appended it (`replay_cursors.rs`). A missing offset
//! permits a scan only on small logs. Bytes read are observed at the real filesystem boundary.
use crate::common::*;
use orq_agent_host_1::agent_host::services::{AppendInput, AppendResult, Clock, IdGen};
use orq_agent_host_2::agent_host::orchestration::testing::create_test_host_on;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::ThreadReadOptions;
use orq_agent_host_store_1::agent_host::store::{AgentThreadStore, ThreadStoreOptions, create_thread_store};
use rt::date::Date;
use rt::testing::{FileReadGuard, on_file_read};

const START: &str = "2026-01-01T00:00:00.000Z";

/// A clock that stays where a test puts it.
struct TestClock(Cell<i64>);
impl Clock for TestClock {
    fn now(&self) -> Date {
        Date::from_ms(self.0.get())
    }
    fn now_iso(&self) -> String {
        rt::date::iso(self.0.get())
    }
}
fn fixed_clock() -> Rc<TestClock> {
    Rc::new(TestClock(Cell::new(rt::date::parse_ms(START).unwrap())))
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
    fn uuid(&self) -> String {
        format!("00000000-0000-4000-8000-{:012}", self.next())
    }
}

fn open_store(root: &TempDir, clock: Rc<TestClock>) -> Rc<dyn AgentThreadStore> {
    create_thread_store(ThreadStoreOptions {
        root_dir: root.path().to_owned(),
        clock: Some(clock),
        id_gen: Some(Rc::new(CountingIds::default())),
        ..Default::default()
    })
}
fn events_path(root: &str) -> String {
    rt::path::join(&[root, "threads/t1/events.ndjson"])
}
fn size_of(path: &str) -> i64 {
    rt::fs::sync::stat(path).unwrap().size
}

fn created() -> DomainEvent {
    let payload = json!({
        "projectPath": "/w/p", "cwd": "/w/p", "title": "New thread", "adapter": "claude", "refId": "claude", "accountId": "acc-1", "home": "account",
        "modelSelection": { "model": "sonnet" }, "runtimeMode": "approval-required",
    });
    domain_event("e-created", "t1", START, "thread.created", payload)
}
fn say_text(id: &str, text: &str) -> DomainEvent {
    let payload = json!({ "messageId": id, "role": "user", "text": text, "streaming": false, "turnId": null });
    domain_event(&format!("e-{id}"), "t1", "2026-01-01T00:00:01.000Z", "thread.message-sent", payload)
}
fn say(id: &str) -> DomainEvent {
    say_text(id, &format!("message {id} ñandú 🎉"))
}
async fn append(store: &Rc<dyn AgentThreadStore>, events: Vec<DomainEvent>) -> AppendResult {
    store.append(AppendInput { thread_id: "t1".into(), events, receipt: None }).await.unwrap()
}

/// Each message's id, and any other event's type.
fn ids(events: &[Rc<DomainEvent>]) -> Vec<String> {
    events.iter().map(|event| event.as_message_sent().map_or_else(|| event.body.type_name().to_owned(), |sent| sent.payload.message_id.clone())).collect()
}
fn seqs(events: &[Rc<DomainEvent>]) -> Vec<i64> {
    events.iter().map(|event| event.seq).collect()
}

/// Observe actual bytes of `t1`'s log without asking the store to report its own read cost.
struct Reads {
    bytes: Rc<Cell<i64>>,
    _observing: FileReadGuard,
}
fn observe_reads(root: &TempDir) -> Reads {
    // A handle's reads carry the real path, and macOS's own temp directory is behind a link.
    let (bytes, logs) = (Rc::new(Cell::new(0)), [events_path(root), events_path(&rt::fs::sync::realpath(root).unwrap())]);
    let counted = bytes.clone();
    let observing = on_file_read(move |path, read| {
        if logs.iter().any(|log| log == path) {
            counted.set(counted.get() + read as i64);
        }
    });
    Reads { bytes, _observing: observing }
}
impl Reads {
    fn bytes(&self) -> i64 {
        self.bytes.get()
    }
    fn clear(&self) {
        self.bytes.set(0);
    }
}

/// A thread of `count` messages after its creation, appended in batches like a live turn's.
async fn seeded(count: usize) -> (TempDir, Rc<dyn AgentThreadStore>, Reads) {
    let root = temp_dir("orq-agent-replay-");
    let reads = observe_reads(&root);
    let store = open_store(&root, fixed_clock());
    append(&store, vec![created()]).await;
    for start in (0..count).step_by(1_000) {
        append(&store, (start..count.min(start + 1_000)).map(|index| say(&format!("m{}", index + 1))).collect()).await;
    }
    reads.clear();
    (root, store, reads)
}

/// a thread idle for the drop interval loses its cursors; reconnects then read the whole log, and its next append starts over
#[rt::test]
async fn a_thread_idle_for_the_drop_interval_loses_its_cursors_reconnects_then_read_the_whole_log_and_its_next_append_starts_over() {
    let root = temp_dir("orq-agent-replay-idle-");
    let clock = fixed_clock();
    let reads = observe_reads(&root);
    let store = open_store(&root, clock.clone());
    append(&store, vec![created(), say("m1"), say("m2")]).await;
    let whole = size_of(&events_path(&root));
    reads.clear();

    clock.0.set(clock.0.get() + (10 * 60_000) - 1);
    assert_eq!(store.drop_idle_replay_cursors(None), 0, "not idle long enough");
    store.read_tail("t1", 2).await.unwrap();
    assert!(reads.bytes() > 0 && reads.bytes() < whole);

    clock.0.set(clock.0.get() + 1);
    assert_eq!(store.drop_idle_replay_cursors(None), 1);
    reads.clear();
    let idle = store.read_tail("t1", 2).await.unwrap().unwrap();
    assert_eq!(ids(&idle.events), ["m2"]);
    assert!(reads.bytes() >= whole, "dropped: read the whole log, same answer");

    append(&store, vec![say("m3")]).await;
    reads.clear();
    let active = store.read_tail("t1", 3).await.unwrap().unwrap();
    assert_eq!(ids(&active.events), ["m3"]);
    assert!(reads.bytes() > 0 && reads.bytes() < whole);
    store.close();
}

/// a reconnect to a large idle chat catches up without reading its whole log
#[rt::test]
async fn a_reconnect_to_a_large_idle_chat_catches_up_without_reading_its_whole_log() {
    let (_root, store, reads) = seeded(0).await;
    let budget = AGENT_CHAT_REPLAY_PAYLOAD_BUDGET_BYTES as usize;
    let host = create_test_host_on(store.clone(), Default::default());
    let seq = append(&store, vec![say_text("old", &"x".repeat(budget)), say("latest")]).await.seq;
    // With the offset in memory the same device can resume by just one event.
    let warm = host.orchestrator.read_thread("t1", Some(seq - 1), Default::default()).await.unwrap();
    let ThreadReadResponse::Events { events, .. } = warm else { panic!("not a replay") };
    assert_eq!(ids(&events), ["latest"]);

    store.drop_idle_replay_cursors(Some(rt::num::MAX_SAFE_INTEGER));
    reads.clear();
    let recent = ThreadReadOptions { window: Some(ThreadReadWindow::Recent), ..Default::default() };
    let resumed = host.orchestrator.read_thread("t1", Some(seq - 1), recent).await.unwrap();
    let ThreadReadResponse::Snapshot { thread } = resumed else { panic!("not a snapshot") };
    assert_eq!(thread.seq, seq);
    assert_eq!(to_value(thread.items.last().unwrap())["id"], "latest");
    assert!(reads.bytes() < budget as i64);
    host.stop().await.unwrap();
    store.close();
}

/// a small gap is read from its line's offset, not the whole log, with the whole log's answer
#[rt::test]
async fn a_small_gap_is_read_from_its_lines_offset_not_the_whole_log_with_the_whole_logs_answer() {
    let (root, store, reads) = seeded(400).await;
    let whole = size_of(&events_path(&root));

    let tail = store.read_tail("t1", 398).await.unwrap().unwrap();
    assert_eq!(ids(&tail.events), ["m398", "m399", "m400"]);
    assert_eq!(seqs(&tail.events), [399, 400, 401]);
    assert_eq!(tail.seq, 401);
    assert!(!tail.truncated);
    assert!(reads.bytes() > 0 && reads.bytes() < whole / 50, "{} of {whole} bytes", reads.bytes());

    // Exactly what the whole read answers.
    let all = store.read_all("t1").await.unwrap();
    assert_eq!(to_value(&tail.events), to_value(&all.events.iter().filter(|event| event.seq > 398).collect::<Vec<_>>()));
    store.close();
}

/// a gap the ring does not hold — older than its capacity, or before this process appended — reads the whole log
#[rt::test]
async fn a_gap_the_ring_does_not_hold_older_than_its_capacity_or_before_this_process_appended_reads_the_whole_log() {
    let (root, store, reads) = seeded(1_000 + 50).await;
    let tail = store.read_tail("t1", 10).await.unwrap().unwrap();
    assert_eq!(tail.events.len(), 1_000 + 50 + 1 - 10);
    assert_eq!(tail.events[0].seq, 11);
    assert!(reads.bytes() >= size_of(&events_path(&root)));

    // A restarted host (a fresh store on the same log): empty ring, whole read, same answer.
    store.close();
    let again = open_store(&root, fixed_clock());
    reads.clear();
    let replay = again.read_tail("t1", 1040).await.unwrap().unwrap();
    assert_eq!(seqs(&replay.events), (1041..=1051).collect::<Vec<_>>());
    assert!(reads.bytes() >= size_of(&events_path(&root)));
    // Its next append fills the ring again.
    append(&again, vec![say("late")]).await;
    reads.clear();
    let late = again.read_tail("t1", 1051).await.unwrap().unwrap();
    assert_eq!(ids(&late.events), ["late"]);
    assert!(reads.bytes() > 0 && reads.bytes() < size_of(&events_path(&root)));
    again.close();
}

/// an offset that no longer holds its line (the log rewritten under it) falls back to the whole log, correctly
#[rt::test]
async fn an_offset_that_no_longer_holds_its_line_the_log_rewritten_under_it_falls_back_to_the_whole_log_correctly() {
    let (root, store, reads) = seeded(60).await;
    // Something rewrote the log behind the store: an early line grew, shifting every later one.
    let events_path = events_path(&root);
    let text = rt::fs::sync::read_file_to_string(&events_path).unwrap();
    rt::fs::sync::write_file(&events_path, text.replacen("message m3 ", "message m3, now somewhat longer, ", 1)).unwrap();
    let whole = size_of(&events_path);
    reads.clear();

    let tail = store.read_tail("t1", 55).await.unwrap().unwrap();
    assert_eq!(ids(&tail.events), ["m55", "m56", "m57", "m58", "m59", "m60"]);
    assert!(!tail.truncated);
    assert!(reads.bytes() > whole, "tried the cursor, then the log");

    // A malformed line past the cursor: the whole read's verdict (truncated) stands.
    let text = rt::fs::sync::read_file_to_string(&events_path).unwrap();
    let mut lines: Vec<&str> = text.split('\n').collect();
    lines[58] = "{not json";
    rt::fs::sync::write_file(&events_path, lines.join("\n")).unwrap();
    reads.clear();
    let cut = store.read_tail("t1", 50).await.unwrap().unwrap();
    assert!(cut.truncated);
    assert!(reads.bytes() >= size_of(&events_path));
    store.close();
}
