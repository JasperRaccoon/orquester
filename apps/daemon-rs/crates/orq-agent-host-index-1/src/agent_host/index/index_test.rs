//! Port of apps/daemon/src/agent-host/index/index.test.ts
//!
//! The index as the host drives it (design 2026-09-23 §C "Catch-up", "Unavailable index"): catch-up from nothing, from a cursor and after
//! the log was rewritten; chunking with loop yields; ordering against live observes; deletion; a driver failure that must not poison later
//! writes, nor lose a turn not started yet; the host's stop; and the driver-less mode.
use super::testing::{AppendedBatch, Draft, LiveTurnInput, TestLog, checkpoint, created, done, live_turn, session, test_logger, turn_start, user_message};
use super::*;
use ::sqlite::Database;
use orq_agent_host_1::agent_host::services::{EventCursor, EventsFromResult};
use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadMessageRole::Assistant;
use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadSessionStatus::{Ready, Running};
use rt::Deferred;
use rt::promise::tick;
use rt::testing::{TempDir, temp_dir};
use std::cell::Cell;

struct Fixture {
    file_path: String,
    index: Rc<dyn ThreadIndex>,
    _dir: TempDir,
}
impl Fixture {
    fn new() -> Self {
        let dir = temp_dir("orq-index-");
        let file_path = dir.join("index.sqlite");
        Self { index: open_at(&file_path), file_path, _dir: dir }
    }
    /// Another index over the same file.
    fn open(&self) -> Rc<dyn ThreadIndex> {
        open_at(&self.file_path)
    }
    fn locked(&self) -> Database {
        let lock = Database::new(&self.file_path).unwrap();
        lock.exec("BEGIN IMMEDIATE").unwrap();
        lock
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.index.close();
    }
}

fn unlock(lock: Database) {
    lock.exec("ROLLBACK").unwrap();
    lock.close().unwrap();
}

fn open_at(file_path: &str) -> Rc<dyn ThreadIndex> {
    create_thread_index(ThreadIndexOptions { file_path: file_path.to_owned(), logger: test_logger(), clock: None })
}

fn meta(log: &TestLog) -> IndexedThreadMeta {
    IndexedThreadMeta { thread_id: log.thread_id.clone(), project_path: "/w/p".into(), title: "T".into() }
}

/// `index.observe({ threadId, ...META, ...batch })`.
fn observe(index: &Rc<dyn ThreadIndex>, log: &TestLog, batch: AppendedBatch) {
    index.observe(ObserveInput { meta: meta(log), events: batch.events, positions: batch.positions });
}

fn live(n: i64, prompt: &str) -> Vec<Draft> {
    live_turn(LiveTurnInput { n, prompt: prompt.to_owned(), ..LiveTurnInput::default() })
}

fn turns(count: i64, from: i64) -> Vec<Draft> {
    (from..from + count).flat_map(|n| live(n, &format!("prompt {n} words"))).collect()
}

fn created_and(rest: impl IntoIterator<Item = Draft>) -> Vec<Draft> {
    std::iter::once(created()).chain(rest).collect()
}

fn catch_up_input(log: &Rc<TestLog>) -> CatchUpInput {
    reading(log, log.reader())
}
fn reading(log: &TestLog, read: ReadEventsFrom) -> CatchUpInput {
    CatchUpInput { meta: meta(log), log_seq: log.last_seq(), read }
}

/// The log's own read, once `gate` opens; `reading` is resolved when it is asked.
fn gated_read(log: &Rc<TestLog>, reading: &Deferred<()>, gate: &Deferred<()>) -> ReadEventsFrom {
    let (log, reading, gate) = (log.clone(), reading.clone(), gate.promise());
    Rc::new(move |cursor: EventCursor| {
        reading.resolve(());
        let (log, gate) = (log.clone(), gate.clone());
        Box::pin(async move {
            gate.await;
            Ok(log.read_events_from(cursor))
        })
    })
}

fn all_turns(index: &Rc<dyn ThreadIndex>, thread_id: &str) -> Vec<String> {
    let turns = index.turns_before(thread_id, TurnsBeforeInput { limit: 10_000, ..TurnsBeforeInput::default() });
    turns.into_iter().map(|turn| turn.turn_id).collect()
}
fn turn_ids(range: std::ops::RangeInclusive<i64>) -> Vec<String> {
    range.map(|n| format!("t{n}")).collect()
}

fn search(index: &Rc<dyn ThreadIndex>, q: &str, limit: f64) -> Vec<ThreadSearchHit> {
    index.search(SearchInput { q: q.to_owned(), limit, project_path: None })
}

fn whole(log: &TestLog) -> Option<IndexCursor> {
    Some(IndexCursor { last_seq: log.last_seq(), last_byte: log.size() })
}

// thread index: catchUp

/// recovers every turn from a large log while yielding to the event loop
#[rt::test]
async fn recovers_every_turn_from_a_large_log_while_yielding_to_the_event_loop() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = Rc::new(TestLog::default());
    log.append(created_and(turns(150, 1))); // 1 201 events

    let loop_turned = Rc::new(Cell::new(false));
    let turned = loop_turned.clone();
    rt::spawn(async move {
        tick().await;
        turned.set(true);
    })
    .detach();
    index.catch_up(catch_up_input(&log)).await;

    assert!(loop_turned.get(), "an immediate queued before the catch-up ran during it");
    assert_eq!(index.cursor(&log.thread_id), Some(IndexCursor { last_seq: 1_201, last_byte: log.size() }));
    assert_eq!(index.total_turns(&log.thread_id), 150);
    assert_eq!(all_turns(index, &log.thread_id), turn_ids(1..=150));
}

/// continues catch-up from a persisted cursor
#[rt::test]
async fn continues_catch_up_from_a_persisted_cursor() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = Rc::new(TestLog::default());
    observe(index, &log, log.append(created_and(turns(2, 1))));
    index.drain().await;
    log.append(turns(3, 3));

    index.catch_up(catch_up_input(&log)).await;
    assert_eq!(index.cursor(&log.thread_id), whole(&log));
    assert_eq!(all_turns(index, &log.thread_id), turn_ids(1..=5));
}

/// re-indexes from byte 0 when the log no longer matches the cursor
#[rt::test]
async fn re_indexes_from_byte_0_when_the_log_no_longer_matches_the_cursor() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let original = TestLog::new("thread-x");
    observe(index, &original, original.append(created_and(turns(3, 1))));
    index.drain().await;

    // Same thread, rewritten: different text, so no line starts at the cursor.
    let rewritten = Rc::new(TestLog::new("thread-x"));
    rewritten.append(created_and(live(7, "entirely different prompt").into_iter().chain(turns(30, 8))));

    index.catch_up(catch_up_input(&rewritten)).await;

    assert_eq!(search(index, "prompt 2 words", 5.0), []);
    assert_eq!(search(index, "entirely different", 5.0).len(), 1);
    assert_eq!(all_turns(index, "thread-x"), turn_ids(7..=37));
}

/// re-indexes a log that got SHORTER than the index (cursor ahead of logSeq)
#[rt::test]
async fn re_indexes_a_log_that_got_shorter_than_the_index() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let original = TestLog::new("thread-y");
    observe(index, &original, original.append(created_and(turns(4, 1))));
    index.drain().await;
    let shorter = Rc::new(TestLog::new("thread-y"));
    shorter.append(created_and(turns(1, 9)));

    index.catch_up(catch_up_input(&shorter)).await;

    assert_eq!(index.total_turns("thread-y"), 1);
    assert_eq!(index.cursor("thread-y"), whole(&shorter));
}

/// leaves unreadable logs behind after catch-up returns
#[rt::test]
async fn leaves_unreadable_logs_behind_after_catch_up_returns() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let unreadable: ReadEventsFrom = Rc::new(|_| {
        Box::pin(async {
            Ok(EventsFromResult { events: Vec::new(), positions: Vec::new(), truncated: false, seq: 0, log_bytes: 0, mismatch: true })
        })
    });
    index.catch_up(CatchUpInput { log_seq: 5, ..reading(&TestLog::new("t-bad"), unreadable) }).await;
    assert_eq!(index.cursor("t-bad"), None);
    assert_eq!(index.coverage("t-bad", 5).await, IndexCoverage::Behind);
}

/// fills the hole a live batch found before the boot catch-up reached its thread
#[rt::test]
async fn fills_the_hole_a_live_batch_found_before_the_boot_catch_up_reached_its_thread() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = Rc::new(TestLog::default());
    log.append(created_and(turns(2, 1)));
    // The host appends and observes before the catch-up loop gets here.
    observe(index, &log, log.append(turns(1, 3)));
    index.drain().await;
    assert_eq!(index.cursor(&log.thread_id), None, "a batch past a hole is not applied");

    index.catch_up(catch_up_input(&log)).await;
    assert_eq!(index.cursor(&log.thread_id), whole(&log));
    assert_eq!(all_turns(index, &log.thread_id), turn_ids(1..=3));
}

/// a live observe queued during a catch-up applies after it, in order
#[rt::test]
async fn a_live_observe_queued_during_a_catch_up_applies_after_it_in_order() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = Rc::new(TestLog::default());
    log.append(created_and(turns(2, 1)));
    let (gate, asked) = (Deferred::new(), Rc::new(Cell::new(false)));
    // The read sees the log as it was when the catch-up asked…
    let (from, opened, was_asked) = (log.clone(), gate.promise(), asked.clone());
    let slow_read: ReadEventsFrom = Rc::new(move |cursor| {
        was_asked.set(true);
        let (result, opened) = (from.read_events_from(cursor), opened.clone());
        Box::pin(async move {
            opened.await;
            Ok(result)
        })
    });
    let running = index.catch_up(reading(&log, slow_read));
    tick().await;
    assert!(asked.get());
    // …and the host appends meanwhile.
    observe(index, &log, log.append(turns(1, 3)));
    gate.resolve(());
    running.await;
    index.drain().await;

    assert_eq!(index.cursor(&log.thread_id), whole(&log));
    assert_eq!(all_turns(index, &log.thread_id), turn_ids(1..=3));
}

/// `tail.then(task)`: a microtask, so what the host just committed is indexed before the next request is read off a socket.
#[rt::test]
async fn an_observed_batch_is_applied_after_the_callers_step_and_before_any_socket_is_looked_at() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = TestLog::default();
    observe(index, &log, log.append(created_and(turns(1, 1))));
    assert_eq!(index.cursor(&log.thread_id), None, "never in the caller's own step");
    // In a task, as the host's request handlers run: there a round is a step of the queue, with no look at the driver.
    let (reader, thread_id) = (index.clone(), log.thread_id.clone());
    let read = rt::spawn(async move {
        rt::promise::after_microtasks(3).await;
        reader.cursor(&thread_id)
    });
    assert_eq!(read.await, whole(&log));
}

// thread index: deleteThread

/// deletes the rows at once and drops what was queued or in flight for the thread
#[rt::test]
async fn deletes_the_rows_at_once_and_drops_what_was_queued_or_in_flight_for_the_thread() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = TestLog::default();
    let other = TestLog::new("other");
    observe(index, &log, log.append(created_and(turns(2, 1))));
    observe(index, &other, other.append(created_and(turns(1, 1))));
    index.drain().await;

    observe(index, &log, log.append(turns(1, 3)));
    index.delete_thread(&log.thread_id);
    assert_eq!(index.cursor(&log.thread_id), None);
    index.drain().await;
    assert_eq!(index.cursor(&log.thread_id), None, "the queued batch was dropped");
    assert_eq!(index.total_turns(&log.thread_id), 0);
    let threads: Vec<_> = search(index, "words", 10.0).into_iter().map(|hit| hit.thread_id).collect();
    assert_eq!(threads, ["other"]);

    let (asked, gate) = (Deferred::new(), Deferred::new());
    let fresh = Rc::new(TestLog::new("in-flight"));
    fresh.append(created_and(turns(2, 1)));
    let running = index.catch_up(reading(&fresh, gated_read(&fresh, &asked, &gate)));
    tick().await;
    assert!(asked.is_settled());
    index.delete_thread(&fresh.thread_id);
    gate.resolve(());
    running.await;
    assert_eq!(index.cursor(&fresh.thread_id), None, "a catch-up in flight stops");
}

// thread index: failures

/// a driver error rolls its batch back without poisoning later ones; catch-up repairs the hole
#[rt::test]
async fn a_driver_error_rolls_its_batch_back_without_poisoning_later_ones() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = Rc::new(TestLog::default());
    observe(index, &log, log.append([created()]));
    index.drain().await;

    let lock = fixture.locked();
    observe(index, &log, log.append(turns(1, 1)));
    index.drain().await;
    unlock(lock);
    assert_eq!(index.cursor(&log.thread_id), Some(IndexCursor { last_seq: 1, last_byte: log.at(2).byte_offset }));

    // The next live batch finds the hole the failed one left…
    observe(index, &log, log.append(turns(1, 2)));
    index.drain().await;
    assert_eq!(index.cursor(&log.thread_id).unwrap().last_seq, 1);

    // …and the catch-up fills it: the writer is healthy again.
    index.catch_up(catch_up_input(&log)).await;
    assert_eq!(index.cursor(&log.thread_id), whole(&log));
    assert_eq!(all_turns(index, &log.thread_id), ["t1", "t2"]);
    assert_eq!(search(index, "prompt 1", 5.0).len(), 1);
}

/// a turn not started yet survives a failed write: the catch-up adopts it at its prompt
#[rt::test]
async fn a_turn_not_started_yet_survives_a_failed_write() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = Rc::new(TestLog::default());
    let id = log.thread_id.as_str();
    observe(index, &log, log.append(created_and(turns(1, 1))));
    let request = log.append([user_message("u2", "prompt 2 words", None), turn_start("u2", None)]);
    let prompt_seq = request.events[0].seq;
    observe(index, &log, request);
    index.drain().await;

    // The adoption's batch fails and rolls back, and the thread's memory (the only place the pending turn lived) is dropped with it.
    let lock = fixture.locked();
    observe(index, &log, log.append([session(Running, Some("t2"), None), done("a2", Some("t2"), "answer 2 words", Assistant)]));
    index.drain().await;
    unlock(lock);
    assert_eq!(index.cursor(id).unwrap().last_seq, prompt_seq + 1, "rolled back");

    // The next batch finds the hole; the catch-up re-feeds from the cursor, on memory rebuilt from the rows.
    observe(index, &log, log.append([session(Ready, None, Some("t2")), checkpoint("t2", 2)]));
    index.drain().await;
    index.catch_up(catch_up_input(&log)).await;

    let first = index.turn_by_ordinal(id, 1).unwrap();
    let second = index.turn_by_ordinal(id, 2).unwrap();
    assert_eq!(second.turn_id, "t2");
    assert_eq!(second.user_message_id.as_deref(), Some("u2"), "adopted, not minted at the session-set");
    assert_eq!((second.first_seq, second.first_byte), (prompt_seq, log.at(prompt_seq).byte_offset));
    assert_eq!(first.end_byte, log.at(prompt_seq).byte_offset, "turn 1 stops at turn 2's prompt");
    assert_eq!(index.cursor(id), whole(&log));
    assert_eq!(all_turns(index, id), ["t1", "t2"]);
}

/// never throws out of observe, even for a malformed batch
#[rt::test]
async fn never_throws_out_of_observe_even_for_a_malformed_batch() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = TestLog::default();
    let batch = log.append([created(), done("m1", None, "hello", Assistant)]);
    observe(index, &log, AppendedBatch { events: batch.events.clone(), positions: Vec::new() });
    index.drain().await;
    assert_eq!(index.cursor(&log.thread_id), None);
    observe(index, &log, batch);
    index.drain().await;
    assert_eq!(index.cursor(&log.thread_id), Some(IndexCursor { last_seq: 2, last_byte: log.size() }));
}

// thread index: stop

/// ends a catch-up at its next chunk boundary, applies what was queued before, then closes
#[rt::test]
async fn ends_a_catch_up_at_its_next_chunk_boundary_applies_what_was_queued_before_then_closes() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = Rc::new(TestLog::default());
    log.append(created_and(turns(150, 1))); // 1 201 events: three chunks
    let queued = TestLog::new("queued");
    let late = TestLog::new("late");

    let running = index.catch_up(catch_up_input(&log));
    // Chunk one is committed and the catch-up is parked on its loop yield.
    tick().await;
    observe(index, &queued, queued.append(created_and(turns(1, 1))));
    let stopped = index.stop();
    assert!(!index.available(), "unavailable at once");
    observe(index, &late, late.append([created()]));
    stopped.await;
    running.await;
    assert!(!index.available());
    assert_eq!(index.cursor(&log.thread_id), None);
    assert_eq!(index.total_turns(&log.thread_id), 0);
    assert_eq!(search(index, "words", 5.0), []);
    index.stop().await;
    index.drain().await;

    // The next boot finds the catch-up's cursor behind the log, and finishes it.
    let next = fixture.open();
    let resumed = next.cursor(&log.thread_id).unwrap();
    assert!(resumed.last_seq > 0);
    assert!(resumed.last_seq < log.last_seq());
    assert_eq!(next.cursor(&queued.thread_id), whole(&queued));
    assert_eq!(next.cursor(&late.thread_id), None, "an observe after the stop was refused");
    next.catch_up(catch_up_input(&log)).await;
    assert_eq!(next.cursor(&log.thread_id), whole(&log));
    assert_eq!(next.total_turns(&log.thread_id), 150);
    next.close();
}

/// a catch-up still reading when the stop lands applies nothing of what it read
#[rt::test]
async fn a_catch_up_still_reading_when_the_stop_lands_applies_nothing_of_what_it_read() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = Rc::new(TestLog::default());
    log.append(created_and(turns(2, 1)));
    let (asked, gate) = (Deferred::new(), Deferred::new());
    let running = index.catch_up(reading(&log, gated_read(&log, &asked, &gate)));
    asked.promise().await;
    let stopped = index.stop();
    gate.resolve(());
    stopped.await;
    running.await;

    let next = fixture.open();
    assert!(next.available());
    assert_eq!(next.cursor(&log.thread_id), None);
    next.close();
}

/// still deletes a thread's rows while it stops
#[rt::test]
async fn still_deletes_a_threads_rows_while_it_stops() {
    let fixture = Fixture::new();
    let index = &fixture.index;
    let log = TestLog::default();
    observe(index, &log, log.append(created_and(turns(1, 1))));
    index.drain().await;
    let (asked, gate) = (Deferred::new(), Deferred::new());
    let other = Rc::new(TestLog::new("other"));
    other.append([created()]);
    // A catch-up in flight holds the stop open.
    index.catch_up(reading(&other, gated_read(&other, &asked, &gate))).detach();
    asked.promise().await;
    let stopped = index.stop();
    index.delete_thread(&log.thread_id);
    gate.resolve(());
    stopped.await;

    let next = fixture.open();
    assert_eq!(next.cursor(&log.thread_id), None, "no catch-up ever visits a deleted thread");
    assert_eq!(next.total_turns(&log.thread_id), 0);
    next.close();
}
