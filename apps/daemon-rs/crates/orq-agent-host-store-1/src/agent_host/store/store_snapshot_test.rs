//! Port of apps/daemon/src/agent-host/store/store.snapshot.test.ts
//!
//! The fold snapshot, `threads/<id>/state.json` (thread-index spec, A2): a cache of the folded state as of one `seq`, so a cold load folds only
//! the log's tail. A cache, never an authority: anything wrong with the file loads as `None` and the caller folds the log from the top.
use super::store_testing::{
    append, assert_fails, created, event, hours_from_now, open, options_at, read_json, say, thread_dir, with_files,
};
use super::{AgentThreadStore, create_thread_store};
use orq_agent_host_1::agent_host::services::{
    AppendResult, AttachmentPutInput, EventCursor, PruneAttachmentsInput, SaveFoldSnapshotInput,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AttachmentRef, DomainEvent, FOLD_SNAPSHOT_VERSION, ThreadFoldState, fold_thread, parse_fold_snapshot_file, restore_fold_state,
    serialize_fold_state,
};
use orq_config_3::config_pkg::{agent_chat_dir, agent_chat_thread_state_path};
use rt::fs::sync;
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::rc::Rc;

type Store = Rc<dyn AgentThreadStore>;

fn temp_root() -> TempDir {
    temp_dir("orq-agent-store-snap-")
}
fn state_path_of(root: &TempDir, id: &str) -> String {
    root.join(&format!("threads/{id}/state.json"))
}

fn fold(events: &[Rc<DomainEvent>]) -> ThreadFoldState {
    fold_thread(events.iter().cloned())
}
/// A thread with a log, and the fold of exactly that log.
async fn seeded(store: &Store, thread_id: &str) -> (AppendResult, ThreadFoldState) {
    let events = vec![created(thread_id), say(thread_id, "m1", "ñandú 🎉"), say(thread_id, "m2", "second")];
    let appended = append(store, thread_id, events).await;
    let state = fold(&appended.events);
    (appended, state)
}
fn snapshot<'a>(appended: &AppendResult, state: &'a ThreadFoldState) -> SaveFoldSnapshotInput<'a> {
    SaveFoldSnapshotInput { thread_id: "t1", seq: appended.seq, log_bytes: appended.log_bytes, state, extras: None }
}
/// A fold that has seen one event the log never got: self-consistent (its head and state are at `seq + 1`), so nothing but a comparison with
/// the log can tell it is ahead.
fn fold_ahead_of(events: &[Rc<DomainEvent>], thread_id: &str) -> ThreadFoldState {
    let mut beyond = say(thread_id, "never-logged", "ahead");
    beyond.seq = events.last().unwrap().seq + 1;
    fold_thread(events.iter().cloned().chain([Rc::new(beyond)]))
}
/// `{ ...file, [key]: value }`, as text.
fn with(file: &Value, key: &str, value: Value) -> String {
    let mut file = file.clone();
    file[key] = value;
    file.to_string()
}

/// a saved fold snapshot loads back as written, on a reopened store
#[rt::test]
async fn saved_snapshot_loads_back() {
    let root = temp_root();
    let iso = "2026-02-03T04:05:06.000Z";
    let store = create_thread_store(options_at(&root, iso));
    let (appended, state) = seeded(&store, "t1").await;
    let extras = json!({ "revertedTo": null, "titleManual": true }).as_object().cloned();
    store.save_fold_snapshot(SaveFoldSnapshotInput { extras: extras.clone(), ..snapshot(&appended, &state) }).await.unwrap();

    let reopened = create_thread_store(options_at(&root, iso));
    let loaded = reopened.load_fold_snapshot("t1").await.unwrap().expect("the snapshot must load");
    assert_eq!(loaded.thread_id, "t1");
    assert_eq!(loaded.seq, 3);
    assert_eq!(loaded.log_bytes, appended.log_bytes);
    assert_eq!(loaded.written_at, iso);
    assert_eq!(loaded.extras, extras);
    assert_eq!(restore_fold_state(&loaded.state), Some(state));

    // And its cursor is one the log honours.
    let cursor = EventCursor { byte_offset: loaded.log_bytes, after_seq: loaded.seq };
    let tail = reopened.read_events_from("t1", cursor).await.unwrap();
    assert!(!tail.mismatch);
    assert_eq!(tail.events, []);
}

/// state.json is stored at the configured path with mode 0600
#[rt::test]
async fn state_is_stored_at_the_configured_path() {
    let appdir = temp_root();
    // `root_dir` is `<appdir>/daemon/agent`, exactly as the host wires it.
    let store = open(&agent_chat_dir(&appdir));
    let (appended, state) = seeded(&store, "t1").await;
    store.save_fold_snapshot(snapshot(&appended, &state)).await.unwrap();
    let stat = sync::stat(&agent_chat_thread_state_path(&appdir, "t1")).unwrap();
    assert_eq!(stat.mode & 0o777, 0o600);
}

/// a missing, corrupt, other-version or other-thread snapshot loads as null
#[rt::test]
async fn unusable_snapshots_load_as_none() {
    let root = temp_root();
    let store = open(&root);
    let (appended, state) = seeded(&store, "t1").await;
    seeded(&store, "t2").await;
    let loaded = |id: &'static str| {
        let store = store.clone();
        async move { store.load_fold_snapshot(id).await.unwrap() }
    };
    assert_eq!(loaded("t1").await, None, "no state.json yet");
    assert_eq!(loaded("never").await, None, "no thread at all");

    store.save_fold_snapshot(snapshot(&appended, &state)).await.unwrap();
    assert!(loaded("t1").await.is_some());
    let good = read_json(&state_path_of(&root, "t1"));

    // Another thread's file, copied into t2's directory.
    sync::write_file(&state_path_of(&root, "t2"), good.to_string()).unwrap();
    assert_eq!(loaded("t2").await, None, "another thread's snapshot");

    let variants = [
        ("corrupt JSON", "{ not json".to_owned()),
        ("a newer version", with(&good, "version", json!(FOLD_SNAPSHOT_VERSION + 1))),
        ("an older version", with(&good, "version", json!(FOLD_SNAPSHOT_VERSION - 1))),
        ("not a snapshot at all", json!([good]).to_string()),
        ("a state that is not a fold", with(&good, "state", json!("nope"))),
    ];
    for (label, contents) in variants {
        sync::write_file(&state_path_of(&root, "t1"), contents).unwrap();
        assert_eq!(loaded("t1").await, None, "{label}");
    }
}

/// loadFoldSnapshot never throws, even for an unusable thread id
#[rt::test]
async fn load_fold_snapshot_never_fails() {
    let root = temp_root();
    let store = open(&root);
    for bad in ["../escape", "", "a/b"] {
        assert_eq!(store.load_fold_snapshot(bad).await.unwrap(), None, "{bad}");
    }
}

/// a snapshot file AHEAD of the log is discarded, never trusted
#[rt::test]
async fn snapshot_ahead_of_the_log_is_discarded() {
    // Written after the append it covers, a snapshot can only trail the log. One that claims more (a log restored from an older backup, a hand
    // edit) would make the fold drop every event appended up to its seq.
    let root = temp_root();
    let store = open(&root);
    let (appended, state) = seeded(&store, "t1").await;
    store.save_fold_snapshot(snapshot(&appended, &state)).await.unwrap();
    let good = read_json(&state_path_of(&root, "t1"));

    let mut later_seq = good.clone();
    later_seq["seq"] = json!(appended.seq + 1);
    later_seq["state"] = json::to_value(&serialize_fold_state(&fold_ahead_of(&appended.events, "t1")));
    let mut later_offset = good.clone();
    later_offset["logBytes"] = json!(appended.log_bytes + 100);
    for (label, planted) in [("a seq past the log's last line", later_seq), ("a byte offset past the log's end", later_offset)] {
        assert!(parse_fold_snapshot_file(planted.clone(), "t1").is_some(), "precondition: {label} is a valid file");
        sync::write_file(&state_path_of(&root, "t1"), planted.to_string()).unwrap();
        assert_eq!(open(&root).load_fold_snapshot("t1").await.unwrap(), None, "{label}");
    }
}

/// a save the log cannot honour is never written
#[rt::test]
async fn dishonoured_save_is_never_written() {
    let root = temp_root();
    let store = open(&root);
    let (appended, state) = seeded(&store, "t1").await;
    store.save_fold_snapshot(snapshot(&appended, &state)).await.unwrap();

    let ahead = fold_ahead_of(&appended.events, "t1");
    let claims = [
        SaveFoldSnapshotInput { seq: appended.seq + 1, state: &ahead, ..snapshot(&appended, &state) },
        SaveFoldSnapshotInput { log_bytes: appended.log_bytes + 1, ..snapshot(&appended, &state) },
    ];
    for claim in claims {
        let label = format!("seq {} logBytes {}", claim.seq, claim.log_bytes);
        store.save_fold_snapshot(claim).await.unwrap();
        // The earlier, honest snapshot is still the one on disk.
        let loaded = store.load_fold_snapshot("t1").await.unwrap().unwrap();
        assert_eq!((loaded.seq, loaded.log_bytes), (appended.seq, appended.log_bytes), "{label}");
    }
}

/// a save whose state is not folded to its seq is refused loudly
#[rt::test]
async fn save_with_another_seq_is_refused() {
    // Such a file could never load (the parser demands state.seq === seq), so writing it would be a silent, permanent cache miss.
    let root = temp_root();
    let store = open(&root);
    let (appended, state) = seeded(&store, "t1").await;
    let wrong = SaveFoldSnapshotInput { seq: appended.seq - 1, ..snapshot(&appended, &state) };
    assert_fails(store.save_fold_snapshot(wrong).await, "fold snapshot seq 2 does not match its state's seq 3");
    assert_eq!(sync::stat(&state_path_of(&root, "t1")).unwrap_err().code(), Some("ENOENT"));
}

/// a snapshot save queued behind a delete does not bring the thread back
#[rt::test]
async fn save_behind_a_delete_does_not_revive_the_thread() {
    let root = temp_root();
    let store = open(&root);
    let (appended, state) = seeded(&store, "t1").await;

    // Fire-and-forget, as the orchestrator does, landing after the delete.
    let deleting = store.delete_thread("t1");
    let saving = store.save_fold_snapshot(snapshot(&appended, &state));
    deleting.await.unwrap();
    saving.await.unwrap();
    store.drain().await.unwrap();

    assert_eq!(sync::stat(&thread_dir(&root, "t1")).unwrap_err().code(), Some("ENOENT"));
    assert_eq!(store.list_threads().await.unwrap(), Vec::<String>::new());
}

/// the snapshot is what the caller handed over at call time
#[rt::test]
async fn snapshot_is_what_was_handed_over() {
    // Saves are fire-and-forget on the write queue while the caller keeps folding: what lands must be the state AS OF `seq`. The input borrows
    // the state only for the call, so the caller is free to fold on before the write lands.
    let root = temp_root();
    let store = open(&root);
    let (appended, mut state) = seeded(&store, "t1").await;
    let extras = json!({ "revertedTo": 1 }).as_object().cloned();
    let saving = store.save_fold_snapshot(SaveFoldSnapshotInput { extras: extras.clone(), ..snapshot(&appended, &state) });
    let as_of_seq = std::mem::replace(&mut state, fold_ahead_of(&appended.events, "t1"));
    saving.await.unwrap();

    let loaded = store.load_fold_snapshot("t1").await.unwrap().unwrap();
    assert_eq!(loaded.extras, extras);
    assert_eq!(restore_fold_state(&loaded.state), Some(as_of_seq));
}

/// two saves land in call order: the later one wins
#[rt::test]
async fn later_save_wins() {
    let root = temp_root();
    let store = open(&root);
    let first = append(&store, "t1", vec![created("t1"), say("t1", "m1", "ñ")]).await;
    let second = append(&store, "t1", vec![say("t1", "m2", "🎉")]).await;

    let whole = fold(&[&first.events[..], &second.events[..]].concat());
    store.save_fold_snapshot(snapshot(&first, &fold(&first.events))).detach();
    store.save_fold_snapshot(snapshot(&second, &whole)).detach();
    store.drain().await.unwrap();

    assert_eq!(store.load_fold_snapshot("t1").await.unwrap().unwrap().seq, second.seq);
}

// --- the attachment sweep reads references off the snapshot ---

async fn put(root: &TempDir, store: &Store, thread_id: &str, label: &str) -> AttachmentRef {
    let source_path = root.write(&format!("src/{thread_id}-{label}.bin"), [1; 8]);
    let input = AttachmentPutInput { thread_id: thread_id.to_owned(), name: format!("{label}.bin"), mime_type: None, source_path };
    store.put_attachment(input).await.unwrap()
}
async fn survivors(store: &Store, thread_id: &str, refs: &[(&'static str, &AttachmentRef)]) -> Vec<&'static str> {
    let mut alive = Vec::new();
    for (label, attachment) in refs {
        if store.resolve_attachment(thread_id, attachment.id()).await.is_ok() {
            alive.push(*label);
        }
    }
    alive
}
async fn prune_all(store: &Store) {
    store.prune_attachments(PruneAttachmentsInput { thread_id: None, now: hours_from_now(48.0) }).await.unwrap();
}

/// the snapshot attachment sweep retains references after tail reverts
///
/// Three threads, swept host-wide the way the boot sweep does it:
/// - `keep`: A in the snapshot's part of the log, C in the tail, B an orphan;
/// - `undo`: E in the snapshot's part, then a tail that adds D and REVERTS to zero turns (dropping E and D), then adds F;
/// - `plain`: never snapshotted: G referenced, H an orphan.
#[rt::test]
async fn sweep_retains_references_after_tail_reverts() {
    let root = temp_root();
    let store = open(&root);
    async fn snapshot_here(store: &Store, thread_id: &str, appended: &AppendResult) {
        let state = fold(&appended.events);
        store.save_fold_snapshot(SaveFoldSnapshotInput { thread_id, ..snapshot(appended, &state) }).await.unwrap();
    }

    let (a, b, c) = (put(&root, &store, "keep", "A").await, put(&root, &store, "keep", "B").await, put(&root, &store, "keep", "C").await);
    let keep_head = append(&store, "keep", vec![created("keep"), with_files("keep", "m1", &[&a])]).await;
    snapshot_here(&store, "keep", &keep_head).await;
    append(&store, "keep", vec![with_files("keep", "m2", &[&c])]).await;

    let (d, e, f) = (put(&root, &store, "undo", "D").await, put(&root, &store, "undo", "E").await, put(&root, &store, "undo", "F").await);
    let undo_head = append(&store, "undo", vec![created("undo"), with_files("undo", "m1", &[&e])]).await;
    snapshot_here(&store, "undo", &undo_head).await;
    let answer = json!({ "messageId": "a1", "role": "assistant", "text": "a1", "streaming": false, "turnId": "T-9", "attachments": [d] });
    let tail = vec![
        event("undo", "e-a1", "thread.message-sent", 2, answer),
        event("undo", "e-revert-undo", "thread.reverted", 3, json!({ "turnCount": 0 })),
        with_files("undo", "m3", &[&f]),
    ];
    append(&store, "undo", tail).await;

    let (g, h) = (put(&root, &store, "plain", "G").await, put(&root, &store, "plain", "H").await);
    append(&store, "plain", vec![created("plain"), with_files("plain", "m1", &[&g])]).await;
    store.drain().await.unwrap();

    prune_all(&store).await;
    // Hand-derived: the tail's revert drops E (which the snapshot alone still references) and D; a thread with no snapshot sweeps as it always
    // did.
    assert_eq!(survivors(&store, "keep", &[("A", &a), ("B", &b), ("C", &c)]).await, ["A", "C"]);
    assert_eq!(survivors(&store, "undo", &[("D", &d), ("E", &e), ("F", &f)]).await, ["F"]);
    assert_eq!(survivors(&store, "plain", &[("G", &g), ("H", &h)]).await, ["G"]);
}

/// a snapshot whose cursor the log does not honour is ignored: the sweep reads the whole log
#[rt::test]
async fn sweep_ignores_a_dishonoured_snapshot() {
    let root = temp_root();
    let store = open(&root);
    let (a, c, x) = (put(&root, &store, "t1", "a").await, put(&root, &store, "t1", "c").await, put(&root, &store, "t1", "x").await);
    let head = append(&store, "t1", vec![created("t1"), with_files("t1", "m1", &[&a])]).await;
    let tail = append(&store, "t1", vec![with_files("t1", "m2", &[&c])]).await;

    // A snapshot that remembers a different second message (x, not a), with a cursor pointing inside the tail's line: its state must not be
    // used.
    let mut other_second = with_files("t1", "m1", &[&x]);
    other_second.seq = 2;
    let state = fold_thread([head.events[0].clone(), Rc::new(other_second)]);
    store.save_fold_snapshot(snapshot(&head, &state)).await.unwrap();
    store.drain().await.unwrap();
    let file = read_json(&state_path_of(&root, "t1"));
    sync::write_file(&state_path_of(&root, "t1"), with(&file, "logBytes", json!(tail.positions[0].byte_offset + 1))).unwrap();

    let reopened = open(&root);
    prune_all(&reopened).await;
    assert_eq!(survivors(&reopened, "t1", &[("a", &a), ("c", &c), ("x", &x)]).await, ["a", "c"]);
}
