//! Port of apps/daemon/src/agent-host/store/store.positions.test.ts
//!
//! Byte positions in `events.ndjson`: what `append` reports for every line it writes, and the ranged reads that
//! trust those positions later: `read_events_from` (a fold snapshot's or the index's cursor) and `read_event_range` (a history page).
//!
//! Offsets are BYTES, so the fixtures carry multi-byte UTF-8 text on purpose: an implementation that counts characters must fail here. Expected
//! positions are found by scanning the file on disk for newline bytes, never by asking the store.
use super::store_testing::{append, appending, assert_fails, created, events_path_of, message_ids, open, say, seqs, size_of};
use orq_agent_host_1::agent_host::services::{
    AppendInput, AppendReceipt, EventByteRange, EventCursor, EventPosition, EventRangeResult, EventsFromResult,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CommandReceiptStatus;
use rt::fs::sync;
use rt::testing::{TempDir, fail_file_calls, temp_dir};
use rt::{Error, json};

fn temp_root() -> TempDir {
    temp_dir("orq-agent-store-pos-")
}
/// Every line of the file, located by scanning for the newline BYTE: the store's own arithmetic is what is under test, so it is not used here.
fn lines_on_disk(path: &str) -> Vec<EventPosition> {
    let bytes = sync::read_file(path).unwrap();
    let mut start = 0;
    let line = |line: &[u8]| {
        let position = EventPosition {
            seq: json::parse(std::str::from_utf8(line).unwrap()).unwrap()["seq"].as_i64().unwrap(),
            byte_offset: start,
            byte_length: line.len() as i64,
        };
        start += position.byte_length;
        position
    };
    bytes.split_inclusive(|byte| *byte == b'\n').map(line).collect()
}
fn cursor(byte_offset: i64, after_seq: i64) -> EventCursor {
    EventCursor { byte_offset, after_seq }
}
fn range(from_byte: i64, to_byte: i64) -> EventByteRange {
    EventByteRange { from_byte, to_byte }
}
/// Overwrites a line in place, its newline kept, so nothing else moves.
fn corrupt(path: &str, line: EventPosition) {
    let mut bytes = sync::read_file(path).unwrap();
    bytes[line.byte_offset as usize..(line.byte_offset + line.byte_length - 1) as usize].fill(b'x');
    sync::write_file(path, bytes).unwrap();
}
fn is_root() -> bool {
    rt::process::getuid() == 0
}
fn eio(message: &str) -> Error {
    Error::new(format!("EIO: {message}")).with_code("EIO")
}

// --- append ---

/// append reports each line's byte offset and length, counted in UTF-8 bytes
#[rt::test]
async fn append_reports_byte_positions() {
    let root = temp_root();
    let store = open(&root);
    let result = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñandú 🎉")]).await;

    let events_path = events_path_of(&root, "t1");
    assert_eq!(result.positions, lines_on_disk(&events_path));
    assert_eq!(result.log_bytes, size_of(&events_path));

    // The fixture really is multi-byte: "ñ" and "ú" cost one byte more than their UTF-16 length, "🎉" two more, so bytes and chars differ by 4.
    let second = result.positions[1];
    let bytes = sync::read_file(&events_path).unwrap();
    let line = std::str::from_utf8(&bytes[second.byte_offset as usize..]).unwrap();
    assert_eq!(second.byte_length - line.encode_utf16().count() as i64, 4);
}

/// a second append continues the offsets where the first one ended
#[rt::test]
async fn second_append_continues_the_offsets() {
    let root = temp_root();
    let store = open(&root);
    let first = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ")]).await;
    let second = append(&store, "t1", vec![say("t1", "m2", "🎉🎉"), say("t1", "m3", "plain")]).await;

    assert_eq!(second.positions[0].byte_offset, first.log_bytes);
    let events_path = events_path_of(&root, "t1");
    assert_eq!([first.positions, second.positions].concat(), lines_on_disk(&events_path));
    assert_eq!(second.log_bytes, size_of(&events_path));
}

/// a reopened store continues from the log's length on disk, not from zero
#[rt::test]
async fn reopened_store_continues_from_disk() {
    let root = temp_root();
    let first = open(&root);
    let before = append(&first, "t1", vec![created("t1"), say("t1", "m1", "ñandú")]).await;
    first.drain().await.unwrap();

    let after = append(&open(&root), "t1", vec![say("t1", "m2", "🎉")]).await;
    let events_path = events_path_of(&root, "t1");
    assert_eq!([before.positions, after.positions].concat(), lines_on_disk(&events_path));
    assert_eq!(after.log_bytes, size_of(&events_path));
}

/// an append with no events reports no positions and the current length
#[rt::test]
async fn empty_append_reports_no_positions() {
    let root = temp_root();
    let store = open(&root);
    let first = append(&store, "t1", vec![created("t1")]).await;
    let receipt = AppendReceipt {
        command_id: "cmd-1".to_owned(),
        thread_id: "t1".to_owned(),
        status: CommandReceiptStatus::Rejected,
        accepted_at: "2026-01-01T00:00:00.000Z".to_owned(),
        error: None,
    };
    let empty = store.append(AppendInput { thread_id: "t1".to_owned(), events: vec![], receipt: Some(receipt) }).await.unwrap();

    assert_eq!(empty.positions, []);
    assert_eq!(empty.log_bytes, first.log_bytes);
    assert_eq!(empty.log_bytes, size_of(&events_path_of(&root, "t1")));
}

/// an append whose fsync fails leaves no trace, so the next one starts clean
#[rt::test]
async fn failed_fsync_leaves_no_trace() {
    // A failed `sync()` leaves the payload in the file although the caller was told the append failed. Kept, it would be a batch nobody
    // acknowledged, and a PARTIAL write would be a torn fragment the next batch is glued onto.
    let root = temp_root();
    let store = open(&root);
    let first = append(&store, "t1", vec![created("t1")]).await;

    let faults = fail_file_calls(|call, _| (call == "fsync").then(|| eio("fsync failed")));
    assert_fails(store.append(appending("t1", vec![say("t1", "m1", "ñandú")])).await, "EIO");
    drop(faults);

    let events_path = events_path_of(&root, "t1");
    assert_eq!(size_of(&events_path), first.log_bytes, "the failed batch was rolled back");

    let next = append(&store, "t1", vec![say("t1", "m2", "🎉")]).await;
    assert_eq!(next.seq, 2, "the failed batch's sequences were never handed out");
    assert_eq!([first.positions, next.positions].concat(), lines_on_disk(&events_path));
    assert_eq!(next.log_bytes, size_of(&events_path));
    let all = store.read_all("t1").await.unwrap();
    assert_eq!(message_ids(&all.events), ["thread.created", "m2"]);
    assert!(!all.truncated);
}

/// an append whose rollback fails too re-reads its counters from disk — no gap, no collision
#[rt::test]
async fn failed_rollback_rereads_the_counters() {
    if is_root() {
        return; // Root ignores file modes.
    }
    // The double fault: the write lands, the fsync fails, and the compensating truncate fails as well (here: the file turned read-only in
    // between). The caller is told the append failed, but the line IS on disk. The store must take the disk's word.
    let root = temp_root();
    let store = open(&root);
    let first = append(&store, "t1", vec![created("t1")]).await;
    let events_path = events_path_of(&root, "t1");

    let log = events_path.clone();
    let faults = fail_file_calls(move |call, _| {
        (call == "fsync").then(|| {
            sync::chmod(&log, 0o400).unwrap();
            eio("fsync failed")
        })
    });
    assert_fails(store.append(appending("t1", vec![say("t1", "m1", "landed anyway")])).await, "EIO");
    drop(faults);
    sync::chmod(&events_path, 0o600).unwrap();

    let on_disk = lines_on_disk(&events_path);
    assert_eq!(on_disk.len(), 2, "the failed batch stayed on disk: nothing could roll it back");
    assert_eq!(store.last_seq("t1").await.unwrap(), 2, "the counter is what the last line on disk says");

    let next = append(&store, "t1", vec![say("t1", "m2", "🎉")]).await;
    assert_eq!(next.seq, 3, "neither re-minted nor skipped");
    assert_eq!([&first.positions[..], &on_disk[1..], &next.positions[..]].concat(), lines_on_disk(&events_path));
    let all = store.read_all("t1").await.unwrap();
    assert_eq!(message_ids(&all.events), ["thread.created", "m1", "m2"]);
    assert!(!all.truncated, "no collision: the log still reads to its end");
}

/// a fragment the rollback could not cut is cut before the next append writes — or that append writes nothing
#[rt::test]
async fn uncut_fragment_is_cut_before_the_next_append() {
    if is_root() {
        return; // Root ignores file modes.
    }
    // A PARTIAL write, then a rollback that cannot truncate: a torn fragment stays at the end of the log. Written straight after, the next
    // batch's first line would be glued onto it: one malformed line `read_all` stops at forever, taking every later event with it.
    let root = temp_root();
    let store = open(&root);
    let first = append(&store, "t1", vec![created("t1")]).await;
    let events_path = events_path_of(&root, "t1");

    let log = events_path.clone();
    let faults = fail_file_calls(move |call, _| {
        (call == "writeFile").then(|| {
            sync::append_file(&log, r#"{"seq":2,"ev"#).unwrap();
            sync::chmod(&log, 0o400).unwrap();
            eio("write failed")
        })
    });
    assert_fails(store.append(appending("t1", vec![say("t1", "m1", "cut short")])).await, "EIO");
    drop(faults);
    assert_eq!(size_of(&events_path), first.log_bytes + 12, "the fragment could not be cut");
    assert_eq!(store.last_seq("t1").await.unwrap(), 1, "the counter is the last COMPLETE line's");

    // Still unwritable: the next append cannot cut the fragment, so it must not write either.
    let refused = store.append(appending("t1", vec![say("t1", "m2", "refused")])).await.unwrap_err();
    assert!(matches!(refused.code(), Some("EACCES" | "EPERM")), "{refused}");
    assert_eq!(size_of(&events_path), first.log_bytes + 12, "nothing was glued onto the fragment");
    assert_eq!(store.last_seq("t1").await.unwrap(), 1);

    sync::chmod(&events_path, 0o600).unwrap();
    let next = append(&store, "t1", vec![say("t1", "m3", "ñandú 🎉")]).await;
    assert_eq!(next.seq, 2, "the failed attempts minted nothing");
    assert_eq!([first.positions, next.positions].concat(), lines_on_disk(&events_path));
    assert_eq!(next.log_bytes, size_of(&events_path));
    let all = store.read_all("t1").await.unwrap();
    assert_eq!(message_ids(&all.events), ["thread.created", "m3"]);
    assert!(!all.truncated, "the log reads cleanly to its end");
}

/// a log that cannot be read for a while never restarts the sequence, on load or after a failed append
#[rt::test]
async fn unreadable_log_never_restarts_the_sequence() {
    if is_root() {
        return; // Root ignores file modes.
    }
    let root = temp_root();
    let events_path = events_path_of(&root, "t1");
    append(&open(&root), "t1", vec![created("t1"), say("t1", "m1", "one")]).await;

    sync::chmod(&events_path, 0o000).unwrap();
    let store = open(&root);
    store.last_seq("t1").await.unwrap();
    assert!(store.thread_error("t1").unwrap().contains("events.ndjson could not be read"));
    let refused = store.append(appending("t1", vec![say("t1", "m2", "refused")])).await.unwrap_err();
    assert!(matches!(refused.code(), Some("EACCES" | "EPERM")), "{refused}");
    sync::chmod(&events_path, 0o600).unwrap();
    assert_eq!(append(&store, "t1", vec![say("t1", "m3", "two")]).await.seq, 3);

    let log = events_path.clone();
    let faults = fail_file_calls(move |call, _| {
        (call == "fsync").then(|| {
            sync::chmod(&log, 0o000).unwrap();
            eio("fsync failed")
        })
    });
    assert_fails(store.append(appending("t1", vec![say("t1", "m4", "landed anyway")])).await, "EIO");
    drop(faults);
    sync::chmod(&events_path, 0o600).unwrap();
    assert_eq!(append(&store, "t1", vec![say("t1", "m5", "three")]).await.seq, 5);

    let all = store.read_all("t1").await.unwrap();
    assert_eq!(message_ids(&all.events), ["thread.created", "m1", "m3", "m4", "m5"]);
    assert!(!all.truncated);
}

/// a last line longer than half a megabyte still seeds the sequence on load
#[rt::test]
async fn long_last_line_still_seeds_the_sequence() {
    let root = temp_root();
    append(&open(&root), "t1", vec![created("t1"), say("t1", "m1", &"x".repeat(600 * 1024))]).await;
    assert_eq!(open(&root).last_seq("t1").await.unwrap(), 2);
}

// --- readEventsFrom ---

/// readEventsFrom returns exactly the events after a recorded cursor, with their positions
#[rt::test]
async fn read_events_from_a_recorded_cursor() {
    let root = temp_root();
    let store = open(&root);
    let first = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñandú")]).await;
    let second = append(&store, "t1", vec![say("t1", "m2", "🎉"), say("t1", "m3", "plain")]).await;
    store.drain().await.unwrap();

    // A fresh instance, as a restarted host reads it.
    let reopened = open(&root);
    let tail = reopened.read_events_from("t1", cursor(first.log_bytes, first.seq)).await.unwrap();
    assert!(!tail.mismatch && !tail.truncated);
    assert_eq!(message_ids(&tail.events), ["m2", "m3"]);
    assert_eq!(tail.positions, second.positions);
    assert_eq!(tail.seq, 4);
    assert_eq!(tail.log_bytes, second.log_bytes);

    // From the top, it is the whole log.
    let whole = reopened.read_events_from("t1", cursor(0, 0)).await.unwrap();
    assert!(!whole.mismatch);
    assert_eq!(message_ids(&whole.events), ["thread.created", "m1", "m2", "m3"]);
    assert_eq!(whole.positions, [first.positions, second.positions].concat());
}

/// readEventsFrom at the end of the log is an empty tail, not a mismatch
#[rt::test]
async fn end_of_the_log_is_an_empty_tail() {
    let root = temp_root();
    let store = open(&root);
    let appended = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ")]).await;

    let tail = store.read_events_from("t1", cursor(appended.log_bytes, appended.seq)).await.unwrap();
    assert_eq!(tail, EventsFromResult { seq: 2, log_bytes: appended.log_bytes, ..Default::default() });
    // A thread with no log yet: the empty cursor is not stale.
    assert_eq!(store.read_events_from("t9", cursor(0, 0)).await.unwrap(), EventsFromResult::default());
}

/// a cursor whose line does not carry afterSeq + 1 is a mismatch
#[rt::test]
async fn cursor_with_another_seq_is_a_mismatch() {
    let root = temp_root();
    let store = open(&root);
    let first = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ")]).await;
    append(&store, "t1", vec![say("t1", "m2", "🎉")]).await;

    // The line at `first.log_bytes` is seq 3: only after_seq 2 matches it.
    for after_seq in [1, 3] {
        let tail = store.read_events_from("t1", cursor(first.log_bytes, after_seq)).await.unwrap();
        assert!(tail.mismatch, "after_seq {after_seq}");
        assert_eq!(tail.events, []);
        assert_eq!(tail.positions, []);
    }
}

/// a log shorter than the cursor's offset is a mismatch
#[rt::test]
async fn shorter_log_is_a_mismatch() {
    let root = temp_root();
    let store = open(&root);
    let appended = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ")]).await;

    let past = store.read_events_from("t1", cursor(appended.log_bytes + 1, appended.seq)).await.unwrap();
    assert!(past.mismatch);
    assert_eq!(past.events, []);
    // No log at all, but a cursor that remembers one.
    assert!(store.read_events_from("t9", cursor(10, 2)).await.unwrap().mismatch);
}

/// a cursor on a newline of a rewritten log is a mismatch: an empty line is never the next line the store wrote
#[rt::test]
async fn cursor_on_a_newline_is_a_mismatch() {
    let root = temp_root();
    let store = open(&root);
    let old = append(&store, "t1", vec![created("t1"), say("t1", "m1", "a"), say("t1", "m2", "x")]).await;
    let old_cursor = cursor(old.positions[2].byte_offset, 2);

    // The same thread id, and a log one byte longer at line two: the old cursor sits on that line's newline, and the line after it carries the
    // cursor's seq + 1: read as an empty line and a continuation, it would pass for one.
    store.delete_thread("t1").await.unwrap();
    let rewritten = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ab"), say("t1", "m2", "y")]).await;
    assert_eq!(rewritten.positions[2].byte_offset, old_cursor.byte_offset + 1, "precondition: a newline lands exactly on the cursor");

    let tail = store.read_events_from("t1", old_cursor).await.unwrap();
    assert!(tail.mismatch);
    assert_eq!(tail.events, []);
    // From the log's start, an empty line is only a line every reader skips.
    assert_eq!(store.read_events_from("t1", cursor(0, 0)).await.unwrap().events.len(), 3);
}

/// an offset inside a line is a mismatch
#[rt::test]
async fn offset_inside_a_line_is_a_mismatch() {
    let root = temp_root();
    let store = open(&root);
    let appended = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ"), say("t1", "m2", "🎉")]).await;
    let tail = store.read_events_from("t1", cursor(appended.positions[1].byte_offset + 1, 1)).await.unwrap();
    assert!(tail.mismatch);
    assert_eq!(tail.events, []);
}

/// a cursor that is not a byte offset at all is a mismatch
/// (TS also tries fractions and NaN, which an `i64` cannot hold)
#[rt::test]
async fn unusable_cursor_is_a_mismatch() {
    // Position -1 means "the file's current position" to `read(2)`, which would quietly read from the top and mint positions off by one.
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ")]).await;
    for bad in [cursor(-1, 0), cursor(0, -1), cursor(1 << 53, 0)] {
        let tail = store.read_events_from("t1", bad).await.unwrap();
        assert!(tail.mismatch, "{bad:?}");
        assert_eq!(tail.events, []);
    }
}

/// readEventsFrom stops at a malformed line, with logBytes past the last good one
#[rt::test]
async fn read_events_from_stops_at_a_malformed_line() {
    let root = temp_root();
    let store = open(&root);
    let events = vec![created("t1"), say("t1", "m1", "ñ"), say("t1", "m2", "🎉"), say("t1", "m3", "z")];
    let appended = append(&store, "t1", events).await;
    store.drain().await.unwrap();
    let third = appended.positions[2];
    corrupt(&events_path_of(&root, "t1"), third);

    let tail = open(&root).read_events_from("t1", cursor(appended.positions[1].byte_offset, 1)).await.unwrap();
    assert!(!tail.mismatch && tail.truncated);
    assert_eq!(message_ids(&tail.events), ["m1"]);
    assert_eq!(tail.positions, appended.positions[1..2]);
    assert_eq!(tail.seq, 2);
    assert_eq!(tail.log_bytes, third.byte_offset);
}

/// a write seen mid-way is not an event: truncated, and logBytes stops before it
#[rt::test]
async fn write_seen_mid_way_is_not_an_event() {
    // A fragment present at load is cut (see below); one that appears AFTER it is a write still in flight, and a read must not mistake it for a
    // line.
    let root = temp_root();
    let store = open(&root);
    let appended = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ"), say("t1", "m2", "🎉")]).await;
    store.drain().await.unwrap();

    let reopened = open(&root);
    assert_eq!(reopened.last_seq("t1").await.unwrap(), 3, "loaded before the write begins");
    sync::append_file(&events_path_of(&root, "t1"), r#"{"seq":4,"eventId":"e4","thr"#).unwrap();
    let tail = reopened.read_events_from("t1", cursor(appended.positions[1].byte_offset, 1)).await.unwrap();
    assert!(!tail.mismatch && tail.truncated);
    assert_eq!(message_ids(&tail.events), ["m1", "m2"]);
    assert_eq!(tail.seq, 3);
    assert_eq!(tail.log_bytes, appended.log_bytes);

    // A cursor sitting right before the in-flight write has nothing to read yet.
    let at_fragment = reopened.read_events_from("t1", cursor(appended.log_bytes, appended.seq)).await.unwrap();
    let expected = EventsFromResult { truncated: true, seq: appended.seq, log_bytes: appended.log_bytes, ..Default::default() };
    assert_eq!(at_fragment, expected);
}

// --- readEventRange ---

/// readEventRange returns exactly the events whose positions it was given
#[rt::test]
async fn read_event_range_returns_its_events() {
    let root = temp_root();
    let store = open(&root);
    let first = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñandú"), say("t1", "m2", "🎉")]).await;
    let second = append(&store, "t1", vec![say("t1", "m3", "plain"), say("t1", "m4", "más 🎉"), say("t1", "m5", "end")]).await;
    store.drain().await.unwrap();

    // seq 3..5: a window that spans the two appends.
    let (from, to) = (first.positions[2], second.positions[1]);
    let window = range(from.byte_offset, to.byte_offset + to.byte_length);
    let page = open(&root).read_event_range("t1", window).await.unwrap();
    assert!(!page.truncated);
    assert_eq!(message_ids(&page.events), ["m2", "m3", "m4"]);
    assert_eq!(seqs(&page.events), [3, 4, 5]);
}

/// a range that starts inside a line is truncated, never a misread
#[rt::test]
async fn range_starting_inside_a_line_is_truncated() {
    let root = temp_root();
    let store = open(&root);
    let appended = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ"), say("t1", "m2", "🎉")]).await;
    let page = store.read_event_range("t1", range(appended.positions[1].byte_offset + 1, appended.log_bytes)).await.unwrap();
    assert_eq!(page, EventRangeResult { events: vec![], truncated: true });
}

/// a range that ends inside a line drops that line and is truncated
#[rt::test]
async fn range_ending_inside_a_line_drops_it() {
    let root = temp_root();
    let store = open(&root);
    let appended = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ"), say("t1", "m2", "🎉")]).await;
    let page = store.read_event_range("t1", range(0, appended.log_bytes - 1)).await.unwrap();
    assert!(page.truncated);
    assert_eq!(message_ids(&page.events), ["thread.created", "m1"]);
}

/// a range past the end of the log reads what is there and says it is short
#[rt::test]
async fn range_past_the_end_says_it_is_short() {
    let root = temp_root();
    let store = open(&root);
    let appended = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ")]).await;
    let page = store.read_event_range("t1", range(appended.positions[1].byte_offset, appended.log_bytes + 500)).await.unwrap();
    assert!(page.truncated);
    assert_eq!(message_ids(&page.events), ["m1"]);

    let missing = store.read_event_range("t9", range(0, 10)).await.unwrap();
    assert_eq!(missing, EventRangeResult { events: vec![], truncated: true });
}

/// an empty range is empty; an unusable one is refused before any read
/// (TS also tries fractions and NaN, which an `i64` cannot hold)
#[rt::test]
async fn empty_range_is_empty_and_unusable_one_refused() {
    let root = temp_root();
    let store = open(&root);
    let appended = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ")]).await;

    let empty = store.read_event_range("t1", range(appended.log_bytes, appended.log_bytes)).await.unwrap();
    assert_eq!(empty, EventRangeResult::default());
    for bad in [range(-1, 10), range(10, 5), range(0, 1 << 53)] {
        assert_eq!(store.read_event_range("t1", bad).await.unwrap_err().name(), "RangeError", "{bad:?}");
    }
}

// --- lastSeq ---

/// lastSeq answers from the log's last line, not a full read
#[rt::test]
async fn last_seq_needs_no_full_read() {
    let root = temp_root();
    let store = open(&root);
    let events = vec![created("t1"), say("t1", "m1", "ñ"), say("t1", "m2", "🎉"), say("t1", "m3", "z")];
    let appended = append(&store, "t1", events).await;
    assert_eq!(store.last_seq("t1").await.unwrap(), appended.seq);
    store.drain().await.unwrap();

    // Corrupt seq 2 in place: a full read stops at seq 1, the last line is fine.
    let events_path = events_path_of(&root, "t1");
    corrupt(&events_path, appended.positions[1]);

    let reopened = open(&root);
    assert_eq!(reopened.last_seq("t1").await.unwrap(), 4);
    assert_eq!(reopened.read_all("t1").await.unwrap().seq, 1, "precondition: a full read stops early");

    assert_eq!(reopened.last_seq("t9").await.unwrap(), 0);
}

// --- a torn trailing fragment on load ---

/// a torn trailing fragment is cut on load, so the next append gets a line of its own
#[rt::test]
async fn torn_fragment_is_cut_on_load() {
    // A crash mid-write leaves a fragment with no newline. Left in place, the next batch is written onto it: one glued, malformed line that
    // `read_all` stops at forever while position-based reads step over it.
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñandú")]).await;
    store.drain().await.unwrap();
    let events_path = events_path_of(&root, "t1");
    let clean = size_of(&events_path);
    let fragment = format!(r#"{{"seq":3,"eventId":"e3","threadId":"t1","text":"{}"#, "x".repeat(200_000));
    sync::append_file(&events_path, fragment).unwrap();

    let reopened = open(&root);
    let appended = append(&reopened, "t1", vec![say("t1", "m2", "🎉")]).await;
    assert_eq!(appended.seq, 3);
    assert_eq!(appended.positions[0].byte_offset, clean, "written where the fragment began");

    let all = reopened.read_all("t1").await.unwrap();
    assert!(!all.truncated);
    assert_eq!(message_ids(&all.events), ["thread.created", "m1", "m2"]);
    let from_top = reopened.read_events_from("t1", cursor(0, 0)).await.unwrap();
    assert!(!from_top.mismatch && !from_top.truncated);
    assert_eq!(from_top.events, all.events);
    assert_eq!(appended.log_bytes, size_of(&events_path));
    let on_disk: Vec<i64> = lines_on_disk(&events_path).iter().map(|line| line.seq).collect();
    assert_eq!(on_disk, [1, 2, 3], "every line on disk decodes");
}

/// a log that is nothing but a fragment is cut to empty
#[rt::test]
async fn log_of_one_fragment_is_cut_to_empty() {
    let root = temp_root();
    let events_path = root.write("threads/t1/events.ndjson", format!(r#"{{"seq":1,"eventId":"e1","text":"{}"#, "x".repeat(200_000)));
    let store = open(&root);
    assert_eq!(store.last_seq("t1").await.unwrap(), 0);
    assert_eq!(size_of(&events_path), 0);

    let appended = append(&store, "t1", vec![created("t1")]).await;
    assert_eq!(appended.seq, 1);
    assert_eq!(appended.positions[0].byte_offset, 0);
    assert_eq!(message_ids(&store.read_all("t1").await.unwrap().events), ["thread.created"]);
}

/// a complete line that does not decode is left alone — only a fragment is cut
#[rt::test]
async fn complete_undecodable_line_is_left_alone() {
    // It ends with its newline, so it is not a write that stopped mid-way: it stays the truncated read, and the file is not touched.
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ")]).await;
    store.drain().await.unwrap();
    let events_path = events_path_of(&root, "t1");
    sync::append_file(&events_path, "{\"seq\":3,\"not\":\"an event\"}\n").unwrap();
    let before = sync::read_file(&events_path).unwrap();

    let reopened = open(&root);
    let all = reopened.read_all("t1").await.unwrap();
    assert_eq!(sync::read_file(&events_path).unwrap(), before, "not a byte changed");
    assert!(all.truncated);
    assert_eq!(message_ids(&all.events), ["thread.created", "m1"]);
}
