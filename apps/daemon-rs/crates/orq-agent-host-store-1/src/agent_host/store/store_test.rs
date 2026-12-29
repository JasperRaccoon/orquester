//! Port of apps/daemon/src/agent-host/store/store.test.ts
//!
//! Thread store durability: the sequence, the torn trailing line, a corrupt `meta.json`, one bad thread never touching another,
//! the atomic head checkpoint, the receipt ring and the attachment rules.
use super::store_testing::{
    activity, append, appending, assert_fails, created, created_payload, event, events_path_of, head_of, hours_from_now, open, options, read,
    say, seqs, size_of, thread_dir, with_files,
};
use super::{AgentThreadStore, ThreadStoreOptions, create_thread_store};
use orq_agent_host_1::agent_host::services::{
    AppendInput, AppendReceipt, AppendableDomainEvent, AttachmentPutInput, CopyPagesOptions, LoadHeadOptions, PruneAttachmentsInput,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AttachmentRef, CommandReceipt, CommandReceiptError, CommandReceiptStatus, ContinueAfterRestart, ThreadForkStrategy, ThreadHead, ThreadItem, fold_thread,
};
use rt::fs::{FileTime, MkdirOptions, RmOptions, sync};
use rt::json::{self, Value};
use rt::testing::{TempDir, fail_file_calls, read_json, temp_dir};
use rt::{Error, path, time};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

type Store = Rc<dyn AgentThreadStore>;

fn temp_root() -> TempDir {
    temp_dir("orq-agent-store-")
}
fn meta_path(root: &TempDir, id: &str) -> String {
    root.join(&format!("threads/{id}/meta.json"))
}
fn attachments_dir_of(root: &TempDir, id: &str) -> String {
    root.join(&format!("threads/{id}/attachments"))
}
fn receipts_path_of(root: &TempDir) -> String {
    root.join("receipts.json")
}
fn message(id: &str) -> AppendableDomainEvent {
    say("t1", id, id)
}
fn append_file(path: &str, data: &str) {
    sync::append_file(path, data).unwrap();
}
fn seqs_on_disk(root: &TempDir) -> Vec<i64> {
    let log = read(&events_path_of(root, "t1"));
    log.split('\n').filter(|line| !line.is_empty()).map(|line| json::parse(line).unwrap()["seq"].as_i64().unwrap()).collect()
}
const META_ONLY: LoadHeadOptions = LoadHeadOptions { seed_runtime: Some(false) };

/// append stamps a per-thread monotonic seq and returns what it persisted
#[rt::test]
async fn append_stamps_a_monotonic_seq() {
    let root = temp_root();
    let store = open(&root);

    let first = append(&store, "t1", vec![created("t1"), message("m1")]).await;
    assert_eq!(seqs(&first.events), [1, 2]);
    assert_eq!(first.seq, 2);

    // A second thread starts its own sequence at 1: there is no global order.
    let other = append(&store, "t2", vec![created("t2")]).await;
    assert_eq!(other.seq, 1);

    let tail = store.read_all("t1").await.unwrap();
    assert_eq!(seqs(&tail.events), [1, 2]);
    assert!(!tail.truncated);
}

/// concurrent appends never reuse a sequence
#[rt::test]
async fn concurrent_appends_never_reuse_a_sequence() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1")]).await;

    let appends: Vec<_> = (0..25).map(|index| store.append(appending("t1", vec![message(&format!("m{index}"))]))).collect();
    let mut seqs = Vec::new();
    for appended in appends {
        seqs.push(appended.await.unwrap().seq);
    }
    seqs.sort_unstable();
    assert_eq!(seqs, (2..27).collect::<Vec<i64>>());

    let tail = store.read_all("t1").await.unwrap();
    assert_eq!(tail.events.len(), 26);
    assert_eq!(tail.seq, 26);
}

/// a first-touch read racing a first-touch append never re-uses a seq
#[rt::test]
async fn first_touch_race_never_reuses_a_seq() {
    // marking a thread loaded BEFORE its disk reads let a read that arrived in that window answer `seq: 0`, and the queued append stamped
    // 1 over sequences already on disk; `read_log` then truncated the thread at the duplicate FOREVER.
    let root = temp_root();
    let first = open(&root);
    append(&first, "t1", vec![created("t1"), message("m1"), message("m2")]).await;
    first.drain().await.unwrap();

    // A fresh instance: nothing is loaded, so both calls race the first load.
    let reopened = open(&root);
    let reading = reopened.read_all("t1");
    let appending = reopened.append(appending("t1", vec![message("m3")]));
    reading.await.unwrap();
    let appended = appending.await.unwrap();
    reopened.drain().await.unwrap();

    assert_eq!(appended.seq, 4, "the append must continue the existing sequence");
    assert_eq!(seqs_on_disk(&root), [1, 2, 3, 4]);
    let tail = reopened.read_all("t1").await.unwrap();
    assert!(!tail.truncated, "a duplicate seq would truncate the thread permanently");
    assert_eq!(tail.events.len(), 4);
}

fn line(seq: i64, id: &str, kind: &str, payload: Value) -> String {
    let mut event = event("t1", id, kind, 3, payload);
    event.seq = seq;
    format!("{}\n", json::stringify(&event))
}

/// an event type from a NEWER host folds inertly and never truncates
#[rt::test]
async fn unknown_event_type_folds_inertly() {
    // the thread log is outside every rollback: events appended by a newer host stay on disk and the older host must still fold them.
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1"), message("m1")]).await;
    store.drain().await.unwrap();

    // A future build appends a type this build has never heard of, then carries on writing events this build DOES know.
    let future = line(3, "e-future", "thread.snoozed", json!({ "until": "2027-01-01T00:00:00.000Z", "nested": { "anything": true } }));
    let text = "written after the unknown event";
    let after = json!({ "messageId": "m2", "role": "user", "text": text, "streaming": false, "turnId": null });
    append_file(&events_path_of(&root, "t1"), &format!("{future}{}", line(4, "e-after", "thread.message-sent", after)));

    let reopened = open(&root);
    let tail = reopened.read_all("t1").await.unwrap();
    assert!(!tail.truncated, "an unknown type is decodable, not malformed");
    assert_eq!(seqs(&tail.events), [1, 2, 3, 4]);
    assert_eq!(tail.seq, 4);
    assert_eq!(reopened.thread_error("t1"), None, "a future event does not mark the thread error");

    // The events after it still reach the fold.
    let state = fold_thread(tail.events.iter().cloned());
    assert!(state.items.iter().any(|item| item.id() == "m2"), "the tail after an unknown event must still fold");
    // …and the unknown event itself changes nothing but the sequence floor.
    assert_eq!(state.seq, 4);
    assert_eq!(state.head.unwrap().seq, 4);

    // The next append continues the sequence rather than re-using 3 or 4.
    assert_eq!(append(&reopened, "t1", vec![message("m3")]).await.seq, 5);
}

/// an unknown type as the LAST line still seeds seq, so no append re-uses it
#[rt::test]
async fn unknown_last_line_still_seeds_seq() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1"), message("m1")]).await;
    store.drain().await.unwrap();
    append_file(&events_path_of(&root, "t1"), &line(3, "e-future", "thread.pinned", json!({})));

    let reopened = open(&root);
    let appended = append(&reopened, "t1", vec![message("m2")]).await;
    assert_eq!(appended.seq, 4, "the sequence must continue past the unknown event");
    assert_eq!(seqs_on_disk(&root), [1, 2, 3, 4], "no sequence is re-used");
    assert!(!reopened.read_all("t1").await.unwrap().truncated);
}

/// genuinely malformed lines still truncate — the rule is unchanged
#[rt::test]
async fn malformed_lines_still_truncate() {
    // Not JSON at all, and a JSON object missing the envelope's own fields: both are corruption, not a newer build.
    for bad in [r#"{"seq":2,"type":"#, r#"{"seq":2,"type":"thread.deleted"}"#] {
        let root = temp_root();
        let store = open(&root);
        append(&store, "t1", vec![created("t1")]).await;
        store.drain().await.unwrap();
        append_file(&events_path_of(&root, "t1"), &format!("{bad}\n"));
        let tail = open(&root).read_all("t1").await.unwrap();
        assert!(tail.truncated, "{bad}");
        assert_eq!(tail.events.len(), 1, "{bad}");
    }
}

/// a malformed middle line truncates the fold at that point
#[rt::test]
async fn malformed_middle_line_truncates_there() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1"), message("m1")]).await;
    store.drain().await.unwrap();

    let events_path = events_path_of(&root, "t1");
    let contents = read(&events_path);
    let lines: Vec<&str> = contents.lines().collect();
    sync::write_file(&events_path, format!("{}\nnot json\n{}\n", lines[0], lines[1])).unwrap();

    let tail = open(&root).read_all("t1").await.unwrap();
    assert_eq!(tail.events.len(), 1, "everything after the bad line is dropped");
    assert!(tail.truncated);
}

/// a thread whose meta.json is corrupt is marked error and still readable
#[rt::test]
async fn corrupt_meta_marks_the_thread_error() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "bad", vec![created("bad")]).await;
    append(&store, "good", vec![created("good")]).await;
    let mut head = head_of(&store, "bad").await;
    head.title = "Bad".to_owned();
    store.save_head(&head).await.unwrap();
    store.drain().await.unwrap();
    sync::write_file(&meta_path(&root, "bad"), "{ not json").unwrap();

    let reopened = open(&root);
    assert_eq!(reopened.load_head("bad", LoadHeadOptions::default()).await.unwrap(), None);
    assert!(reopened.thread_error("bad").unwrap().contains("meta.json"));
    // The other thread is untouched: one bad directory never spreads.
    assert_eq!(reopened.thread_error("good"), None);
    let good = reopened.read_all("good").await.unwrap();
    assert_eq!(good.events.len(), 1);
    assert!(!good.truncated);
    // And the bad thread's LOG is still the record.
    assert_eq!(reopened.read_all("bad").await.unwrap().events.len(), 1);
}

/// everyone who asks while a thread is read again gets that read's answer
#[rt::test]
async fn a_second_read_answers_everyone_who_asks() {
    let root = temp_root();
    sync::mkdir(&meta_path(&root, "t1"), MkdirOptions { recursive: true, ..Default::default() }).unwrap();
    let store = open(&root);
    store.load_head("t1", LoadHeadOptions::default()).await.unwrap();

    let first = store.reread_thread("t1");
    let mut answers = vec![first.clone()];
    while !first.is_settled() {
        answers.push(store.reread_thread("t1"));
        rt::promise::tick().await;
    }
    for answer in answers {
        assert!(answer.await.unwrap().contains("meta.json is unreadable"));
    }
}

/// a second read asked for before the thread is loaded does not answer for a later one
#[rt::test]
async fn an_early_second_read_does_not_answer_a_later_one() {
    let root = temp_root();
    let meta = meta_path(&root, "t1");
    sync::mkdir(&meta, MkdirOptions { recursive: true, ..Default::default() }).unwrap();
    let store = open(&root);
    store.load_head("t1", META_ONLY).await.unwrap();
    assert!(store.reread_thread("t1").await.unwrap().contains("meta.json is unreadable"));

    sync::rmdir(&meta).unwrap();
    store.load_head("t1", LoadHeadOptions::default()).await.unwrap();
    assert_eq!(store.reread_thread("t1").await, None);
}

/// a head saved after a failed read of meta.json keeps the fork's strategy it could not read
#[rt::test]
async fn a_save_after_a_failed_read_keeps_the_forks_strategy() {
    let root = temp_root();
    let writer = open(&root);
    append(&writer, "t1", vec![created("t1")]).await;
    let head = head_of(&writer, "t1").await;
    writer.save_head(&ThreadHead { fork_strategy: Some(ThreadForkStrategy::Transcript), ..head.clone() }).await.unwrap();

    let file = meta_path(&root, "t1");
    let aside = format!("{file}.aside");
    sync::rename(&file, &aside).unwrap();
    sync::mkdir(&file, MkdirOptions::default()).unwrap();
    let store = open(&root);
    let titled = |title: &str| ThreadHead { title: title.to_owned(), ..head.clone() };
    store.load_head("t1", LoadHeadOptions::default()).await.unwrap();
    assert!(store.save_head(&titled("Too early")).await.unwrap_err().message().contains("meta.json is unreadable"));

    sync::rmdir(&file).unwrap();
    sync::rename(&aside, &file).unwrap();
    store.save_head(&titled("First")).await.unwrap();
    store.save_head(&titled("Second")).await.unwrap();
    let saved = read_json(&file);
    assert_eq!(saved["title"], "Second");
    assert_eq!(saved["forkStrategy"], "transcript");
}

/// a meta.json that does not match the schema marks the thread error
#[rt::test]
async fn schema_mismatch_marks_the_thread_error() {
    let root = temp_root();
    root.write("threads/t1/meta.json", r#"{"id":"t1","adapter":"not-an-adapter"}"#);
    let store = open(&root);
    assert_eq!(store.load_head("t1", LoadHeadOptions::default()).await.unwrap(), None);
    assert!(store.thread_error("t1").unwrap().contains("schema"));
}

/// a metadata-only head read never scans a malformed event log
#[rt::test]
async fn metadata_only_read_skips_the_log() {
    let root = temp_root();
    let writer = open(&root);
    append(&writer, "t1", vec![created("t1")]).await;
    writer.save_head(&head_of(&writer, "t1").await).await.unwrap();
    writer.drain().await.unwrap();
    writer.close();
    append_file(&events_path_of(&root, "t1"), "{malformed}\n");

    let reader = open(&root);
    let loaded = reader.load_head("t1", META_ONLY).await.unwrap();
    assert_eq!(loaded.unwrap().id, "t1");
    assert_eq!(reader.thread_error("t1"), None, "events.ndjson was not inspected");
}

/// a metadata-only head read never rolls a seeded thread's head back to meta.json
#[rt::test]
async fn metadata_only_read_keeps_the_seeded_head() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1")]).await;
    store.save_head(&head_of(&store, "t1").await).await.unwrap();
    // Between two checkpoints the seeded head moves on and meta.json does not.
    append(&store, "t1", vec![message("m1")]).await;
    store.drain().await.unwrap();
    assert_eq!(read_json(&meta_path(&root, "t1"))["seq"], 1);

    let meta_only = store.load_head("t1", META_ONLY).await.unwrap();
    assert_eq!(meta_only.unwrap().seq, 2, "the seeded head answers, not the older file");
    assert_eq!(head_of(&store, "t1").await.seq, 2, "and the seeded head is left as it was");
}

/// meta.json is checkpointed every 50 events
#[rt::test]
async fn meta_is_checkpointed_every_50_events() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1")]).await;
    store.drain().await.unwrap();

    let meta = meta_path(&root, "t1");
    assert_eq!(sync::stat(&meta).unwrap_err().code(), Some("ENOENT"), "nothing is written before the checkpoint threshold");

    append(&store, "t1", (0..49).map(|i| message(&format!("m{i}"))).collect()).await;
    append(&store, "t1", vec![message("m49")]).await;
    store.drain().await.unwrap();

    let written = read_json(&meta);
    assert_eq!(written["id"], "t1");
    assert_eq!(written["seq"], 50, "the checkpoint fires ON the 50th event");
}

/// the Agent Profile is rebuilt from the log alone: meta.json and state.json are caches
#[rt::test]
async fn agent_profile_is_rebuilt_from_the_log() {
    let root = temp_root();
    let store = open(&root);
    let mut payload = created_payload();
    payload["profileId"] = json!("p1");
    payload["profileRevision"] = json!("3");
    let with_profile = event("t1", "e-created", "thread.created", 0, payload);
    let meta = |payload: Value, id: &str| event("t1", id, "thread.meta-updated", 2, payload);
    append(&store, "t1", vec![with_profile, meta(json!({ "title": "Renamed" }), "e-rename")]).await;
    assert_eq!(head_of(&store, "t1").await.profile_id.as_deref(), Some("p1"), "the store's own projection");
    append(&store, "t1", vec![meta(json!({ "profileId": "p2", "profileRevision": "1" }), "e-switch")]).await;
    assert_eq!(head_of(&store, "t1").await.profile_id.as_deref(), Some("p2"));
    store.drain().await.unwrap();
    store.close();

    // Every cache gone: the next store has only `events.ndjson`.
    for cache in ["meta.json", "state.json"] {
        sync::rm(&path::join(&[&thread_dir(&root, "t1"), cache]), rt::fs::RmOptions::FORCE).unwrap();
    }
    let reopened = open(&root);
    let head = |events: &[_]| fold_thread(events.iter().cloned()).head.unwrap();
    assert_eq!(head(&reopened.read_all("t1").await.unwrap().events).profile_id.as_deref(), Some("p2"));

    append(&reopened, "t1", vec![meta(json!({ "profileId": "" }), "e-global")]).await;
    let head: Rc<_> = head(&reopened.read_all("t1").await.unwrap().events);
    assert!(json::to_value(&*head).get("profileId").is_none(), "\"\" is Global");
}

/// the store's own projection keeps a forked chat's lineage
#[rt::test]
async fn the_stores_own_projection_keeps_the_lineage() {
    let root = temp_root();
    let store = open(&root);
    let lineage = json!({ "parentThreadId": "t0", "relation": "fork", "createdAt": "2026-01-01T00:00:00.000Z" });
    let mut payload = created_payload();
    payload["lineage"] = lineage.clone();
    append(&store, "t1", vec![event("t1", "e-created", "thread.created", 0, payload), message("m1")]).await;
    assert_eq!(json::to_value(&head_of(&store, "t1").await.lineage), lineage);
}

/// saveHead wins over the store's own projection and survives a reopen
#[rt::test]
async fn save_head_wins_and_survives_a_reopen() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1")]).await;
    let mut head = head_of(&store, "t1").await;
    let marker = json!({ "turnId": "T-9", "prepared": true, "markedAt": "2026-09-27T08:00:00.000Z" });
    head.continue_after_restart = Some(json::from_value::<ContinueAfterRestart>(marker.clone()).unwrap());
    store.save_head(&head).await.unwrap();
    store.drain().await.unwrap();

    // The stamp too: a marker that lost its stamp could never continue a turn the host's own teardown settled.
    let loaded = head_of(&open(&root), "t1").await;
    assert_eq!(json::to_value(&loaded)["continueAfterRestart"], marker);
}

/// goal-resume and goal-hold markers survive appends and a reopen, and clear explicitly
#[rt::test]
async fn goal_markers_survive_and_clear_explicitly() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1")]).await;
    let mut head = head_of(&store, "t1").await;
    (head.resume_goal_after_restart, head.goal_held_for_handover) = (true, true);
    store.save_head(&head).await.unwrap();
    // The store's own projection carries it forward across appends: no domain event names it, so only a `save_head` may move it.
    append(&store, "t1", vec![message("m1")]).await;
    let markers = |head: &super::ThreadHead| (head.resume_goal_after_restart, head.goal_held_for_handover);
    assert_eq!(markers(&head_of(&store, "t1").await), (true, true));
    store.drain().await.unwrap();
    store.close();

    // The boot candidate check reads meta.json alone, like `isOrphanedHead`.
    let persisted = open(&root).load_head("t1", META_ONLY).await.unwrap();
    assert_eq!(markers(&persisted.unwrap()), (true, true));

    let reopened = open(&root);
    let mut loaded = head_of(&reopened, "t1").await;
    assert_eq!(markers(&loaded), (true, true));
    // Cleared by the next head save that omits it.
    loaded.resume_goal_after_restart = false;
    reopened.save_head(&loaded).await.unwrap();
    reopened.drain().await.unwrap();
    reopened.close();
    let after = open(&root);
    assert_eq!(markers(&head_of(&after, "t1").await), (false, true));
    assert!(read_json(&meta_path(&root, "t1")).get("resumeGoalAfterRestart").is_none());
    loaded.goal_held_for_handover = false;
    after.save_head(&loaded).await.unwrap();
    after.drain().await.unwrap();
    assert_eq!(markers(&head_of(&open(&root), "t1").await), (false, false));
}

/// a failing ref cleanup aborts the delete rather than orphaning refs
#[rt::test]
async fn failing_ref_cleanup_aborts_the_delete() {
    let root = temp_root();
    let store = create_thread_store(ThreadStoreOptions {
        delete_thread_refs: Some(Rc::new(|_| Box::pin(async { Err(Error::new("git is busy")) }))),
        ..options(&root)
    });
    append(&store, "t1", vec![created("t1")]).await;
    assert_fails(store.delete_thread("t1").await, "git is busy");
    // Still whole, so the delete can be retried.
    sync::stat(&thread_dir(&root, "t1")).unwrap();
    assert_eq!(store.list_threads().await.unwrap(), ["t1"]);
}

/// listThreads names every directory on disk; deleteThread removes one whole
#[rt::test]
async fn list_and_delete_threads() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "a", vec![created("a")]).await;
    append(&store, "b", vec![created("b")]).await;
    store.drain().await.unwrap();
    assert_eq!(store.list_threads().await.unwrap(), ["a", "b"]);

    store.delete_thread("a").await.unwrap();
    assert_eq!(store.list_threads().await.unwrap(), ["b"]);
    assert!(sync::stat(&thread_dir(&root, "a")).is_err());
}

/// a raw frame that comes after the delete does not make the directory again
#[rt::test]
async fn a_raw_frame_after_the_delete_makes_no_directory() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "a", vec![created("a")]).await;
    store.delete_thread("a").await.unwrap();
    store.log_raw_frame("a", &json!({ "type": "late" }));
    store.drain().await.unwrap();
    assert!(store.list_threads().await.unwrap().is_empty());

    // The same id created again is logged as any other.
    append(&store, "a", vec![created("a")]).await;
    store.log_raw_frame("a", &json!({ "type": "first" }));
    store.drain().await.unwrap();
    assert!(sync::stat(&path::join(&[&thread_dir(&root, "a"), "raw.ndjson"])).is_ok());
}

// --- receipts ---

fn append_receipt() -> AppendReceipt {
    AppendReceipt {
        command_id: "cmd-1".to_owned(),
        thread_id: "t1".to_owned(),
        status: CommandReceiptStatus::Accepted,
        accepted_at: "2026-01-01T00:00:00.000Z".to_owned(),
        error: None,
    }
}
fn receipt(i: i64) -> CommandReceipt {
    AppendReceipt { command_id: format!("cmd-{i}"), ..append_receipt() }.with_seq(i)
}
async fn receipt_seq(store: &Store, command_id: &str) -> Option<i64> {
    store.get_receipt(command_id).await.unwrap().map(|receipt| receipt.seq)
}

/// a receipt is written with the events and replays their sequence
#[rt::test]
async fn receipt_replays_the_events_sequence() {
    let root = temp_root();
    let store = open(&root);
    let events = vec![created("t1"), message("m1")];
    let result = store.append(AppendInput { thread_id: "t1".to_owned(), events, receipt: Some(append_receipt()) }).await.unwrap();
    store.drain().await.unwrap();

    let receipt = store.get_receipt("cmd-1").await.unwrap().unwrap();
    assert_eq!(receipt.seq, result.seq);
    assert_eq!(receipt.status, CommandReceiptStatus::Accepted);
    assert_eq!(receipt.thread_id, "t1");

    let reopened = open(&root);
    assert_eq!(receipt_seq(&reopened, "cmd-1").await, Some(result.seq));
    assert_eq!(receipt_seq(&reopened, "never-seen").await, None);
}

/// an append whose receipt cannot be written still succeeds, and the next write carries the receipt
#[rt::test]
async fn unwritable_receipt_does_not_fail_the_append() {
    let root = temp_root();
    let warnings = Rc::new(RefCell::new(Vec::new()));
    let warned = warnings.clone();
    let warn: Rc<dyn Fn(&str, Value)> = Rc::new(move |text, _| warned.borrow_mut().push(text.to_owned()));
    let store = create_thread_store(ThreadStoreOptions { warn: Some(warn), ..options(&root) });
    let accepted = |command_id: &str| Some(AppendReceipt { command_id: command_id.to_owned(), ..append_receipt() });
    assert_eq!(receipt_seq(&store, "cmd-1").await, None);
    // A directory in the file's place: no rename over it succeeds.
    sync::mkdir(&receipts_path_of(&root), MkdirOptions::default()).unwrap();

    let input = AppendInput { thread_id: "t1".to_owned(), events: vec![created("t1")], receipt: accepted("cmd-1") };
    assert_eq!(seqs(&store.append(input).await.unwrap().events), [1]);
    assert_eq!(head_of(&store, "t1").await.seq, 1);
    assert_eq!(receipt_seq(&store, "cmd-1").await, Some(1));
    assert_eq!(*warnings.borrow(), ["agent-host: an append's receipt could not be written"]);

    sync::rm(&receipts_path_of(&root), RmOptions::RECURSIVE_FORCE).unwrap();
    let input = AppendInput { thread_id: "t1".to_owned(), events: vec![message("m1")], receipt: accepted("cmd-2") };
    store.append(input).await.unwrap();
    let reopened = open(&root);
    assert_eq!(receipt_seq(&reopened, "cmd-1").await, Some(1));
    assert_eq!(receipt_seq(&reopened, "cmd-2").await, Some(2));
}

/// a rejected receipt is persisted too, so a retry replays the rejection
#[rt::test]
async fn rejected_receipt_is_persisted() {
    let root = temp_root();
    let store = open(&root);
    let error = CommandReceiptError { code: "TURN_ACTIVE".to_owned(), message: "a turn is already running".to_owned(), detail: None, origin: rt::Origin::new() };
    let rejected = CommandReceipt { status: CommandReceiptStatus::Rejected, error: Some(error.clone()), seq: 0, ..receipt(0) };
    store.put_receipt(CommandReceipt { command_id: "cmd-bad".to_owned(), ..rejected }).await.unwrap();
    store.drain().await.unwrap();
    let receipt = open(&root).get_receipt("cmd-bad").await.unwrap().unwrap();
    assert_eq!(receipt.status, CommandReceiptStatus::Rejected);
    assert_eq!(receipt.error, Some(error));
}

/// the receipt ring evicts oldest-first at 500
#[rt::test]
async fn receipt_ring_evicts_oldest_first() {
    let root = temp_root();
    let store = open(&root);
    let ring: Vec<CommandReceipt> = (0..500).map(receipt).collect();
    root.write("receipts.json", json!({ "version": 1, "receipts": ring }).to_string());
    store.put_receipt(receipt(500)).await.unwrap();
    store.put_receipt(receipt(501)).await.unwrap();
    store.drain().await.unwrap();
    assert_eq!(receipt_seq(&store, "cmd-0").await, None, "the oldest are gone");
    assert_eq!(receipt_seq(&store, "cmd-1").await, None);
    assert_eq!(receipt_seq(&store, "cmd-2").await, Some(2));
    assert_eq!(receipt_seq(&store, "cmd-501").await, Some(501));

    assert_eq!(read_json(&receipts_path_of(&root))["receipts"].as_array().unwrap().len(), 500);
    let reopened = open(&root);
    assert_eq!(receipt_seq(&reopened, "cmd-1").await, None);
    assert_eq!(receipt_seq(&reopened, "cmd-501").await, Some(501));
}

/// an unreadable receipts file costs at most a replayed command, never a thread
#[rt::test]
async fn unreadable_receipts_file_is_survived() {
    let root = temp_root();
    root.write("receipts.json", "}}} not json");
    let store = open(&root);
    assert_eq!(receipt_seq(&store, "cmd-1").await, None);
    let input = AppendInput { thread_id: "t1".to_owned(), events: vec![created("t1")], receipt: Some(append_receipt()) };
    let result = store.append(input).await.unwrap();
    assert_eq!(receipt_seq(&store, "cmd-1").await, Some(result.seq));
}

// --- attachments ---

fn write_source(root: &TempDir, name: &str, bytes: i64) -> String {
    let file = root.write(&format!("src/{name}"), "");
    sync::truncate(&file, bytes).unwrap();
    file
}
fn put_input(name: &str, mime_type: Option<&str>, source_path: String) -> AttachmentPutInput {
    AttachmentPutInput { thread_id: "t1".to_owned(), name: name.to_owned(), mime_type: mime_type.map(str::to_owned), source_path }
}
async fn put(store: &Store, name: &str, mime_type: Option<&str>, source_path: String) -> AttachmentRef {
    store.put_attachment(put_input(name, mime_type, source_path)).await.unwrap()
}
async fn prune(store: &Store, hours: f64) {
    store.prune_attachments(PruneAttachmentsInput { thread_id: Some("t1".to_owned()), now: hours_from_now(hours) }).await.unwrap();
}
async fn prune_all(store: &Store, hours: f64) {
    store.prune_attachments(PruneAttachmentsInput { thread_id: None, now: hours_from_now(hours) }).await.unwrap();
}
async fn resolves(store: &Store, attachment: &AttachmentRef) {
    store.resolve_attachment("t1", attachment.id()).await.unwrap();
}
async fn is_gone(store: &Store, attachment: &AttachmentRef) {
    assert_fails(store.resolve_attachment("t1", attachment.id()).await, "not found");
}
/// 600 rows: past the 500-row window the fold keeps.
fn noise() -> Vec<AppendableDomainEvent> {
    (0..600).map(|i| activity(&format!("noise-{i}"), "noise", json!({ "i": i }))).collect()
}

/// putAttachment copies the file, names the thread in the id and stats the size
#[rt::test]
async fn put_attachment_copies_and_stats() {
    let root = temp_root();
    let store = open(&root);
    let source = write_source(&root, "shot.PNG", 64);
    let attachment = put(&store, "shot.PNG", Some("IMAGE/PNG"), source.clone()).await;
    let AttachmentRef::Image(image) = &attachment else { panic!("{attachment:?} is no image") };
    assert_eq!(image.size_bytes, 64);
    assert!(image.id.starts_with("t1-"), "id {} names its thread", image.id);

    let resolved = store.resolve_attachment("t1", &image.id).await.unwrap();
    // The reply names the absolute path the composer puts in the prompt.
    assert_eq!(image.path.as_ref(), Some(&resolved));
    assert_eq!(path::dirname(&resolved), attachments_dir_of(&root, "t1"));
    let stem = image.id.strip_suffix("-png").unwrap();
    assert_eq!(path::basename(&resolved), format!("{stem}.png"), "the extension is not doubled");

    // Copied, not linked: editing the delivered file must not touch the source.
    sync::write_file(&resolved, [2; 8]).unwrap();
    assert_eq!(size_of(&source), 64);
}

/// an attachment stored after its thread's deletion is refused and makes no folder
#[rt::test]
async fn an_attachment_stored_after_its_threads_deletion_is_refused_and_makes_no_folder() {
    let root = temp_root();
    let store = open(&root);
    let source = write_source(&root, "shot.png", 64);
    let missing = |error: Error| assert_eq!((error.code(), error.message()), (Some("THREAD_NOT_FOUND"), "Thread 't1' was not found."));

    put(&store, "before.png", Some("image/png"), source.clone()).await;
    // One already asked for as the deletion starts, one after it.
    let deletion = store.delete_thread("t1");
    let during = store.put_attachment(put_input("during.png", Some("image/png"), source.clone()));
    deletion.await.unwrap();
    missing(during.await.unwrap_err());
    missing(store.put_attachment(put_input("after.png", Some("image/png"), source.clone())).await.unwrap_err());
    let page = AttachmentPutInput { thread_id: "t2".to_owned(), ..put_input("page.html", Some("text/html"), source) };
    store.put_attachment(page).await.unwrap();
    let copying = store.copy_pages("t2", "t1", Rc::new(|_| true), CopyPagesOptions::default()).unwrap();
    missing(copying.await.unwrap_err());
    assert!(sync::stat(&thread_dir(&root, "t1")).is_err());
}

/// resolveAttachment reads legacy ids without an extension suffix
#[rt::test]
async fn resolves_ids_without_an_extension_suffix() {
    let root = temp_root();
    let id = "t1-3f2504e0-4f89-41d3-9a0c-0305e82c3301";
    root.write(&format!("threads/t1/attachments/{id}.png"), "legacy attachment");
    let resolved = open(&root).resolve_attachment("t1", id).await.unwrap();
    assert_eq!(read(&resolved), "legacy attachment");
}

/// resolveAttachment reads files stored under the doubled `<id>.<ext>` name
#[rt::test]
async fn resolves_doubled_extension_names() {
    let root = temp_root();
    let id = "t1-3f2504e0-4f89-41d3-9a0c-0305e82c3301-txt";
    root.write(&format!("threads/t1/attachments/{id}.txt"), "legacy attachment");
    let resolved = open(&root).resolve_attachment("t1", id).await.unwrap();
    assert_eq!(read(&resolved), "legacy attachment");
}

/// an attachment id belonging to another thread is refused, not looked up
#[rt::test]
async fn foreign_attachment_id_is_refused() {
    let root = temp_root();
    let store = open(&root);
    let attachment = put(&store, "a.bin", None, write_source(&root, "a.bin", 8)).await;
    // The file arm names its absolute path too.
    let AttachmentRef::File(file) = &attachment else { panic!("{attachment:?} is no file") };
    assert_eq!(file.path, Some(store.resolve_attachment("t1", &file.id).await.unwrap()));

    assert_fails(store.resolve_attachment("t2", &file.id).await, "does not belong");
    // A traversal-shaped id never parses.
    assert_fails(store.resolve_attachment("t1", "../../../etc/passwd").await, "does not belong");
    assert_fails(store.resolve_attachment("t1", "t1-00000000-0000-4000-8000-000000009999-bin").await, "not found");
}

/// an image MIME type applies the image size cap even to a binary filename
#[rt::test]
async fn image_mime_applies_the_image_cap() {
    let root = temp_root();
    let store = open(&root);
    let big = write_source(&root, "image.bin", 11 * 1024 * 1024);
    assert_fails(store.put_attachment(put_input("image.bin", Some("image/png"), big.clone())).await, "over the");
    // The same bytes with a non-image MIME type are under the 50 MiB file limit.
    let attachment = put(&store, "big.bin", Some("application/octet-stream"), big).await;
    assert!(matches!(attachment, AttachmentRef::File(_)));
}

/// pruneAttachments keeps referenced files and sweeps stale orphans
#[rt::test]
async fn prune_keeps_referenced_and_sweeps_orphans() {
    let root = temp_root();
    let store = open(&root);
    let kept = put(&store, "kept.bin", None, write_source(&root, "kept.bin", 8)).await;
    let orphan = put(&store, "orphan.bin", None, write_source(&root, "orphan.bin", 8)).await;
    append(&store, "t1", vec![created("t1"), with_files("t1", "m1", &[&kept])]).await;
    store.drain().await.unwrap();

    // Right now nothing is swept: an unreferenced upload inside the grace window is a turn that has not dispatched yet.
    prune(&store, 1.0).await;
    resolves(&store, &orphan).await;

    // Two days later it is an orphan.
    prune(&store, 48.0).await;
    resolves(&store, &kept).await;
    is_gone(&store, &orphan).await;
}

/// a published page stays while any log line names it, past the fold's window
#[rt::test]
async fn published_page_stays_while_the_log_names_it() {
    let root = temp_root();
    let store = open(&root);
    let page = put(&store, "page.html", Some("text/html"), write_source(&root, "page.html", 64)).await;
    let orphan_page = put(&store, "page.html", Some("text/html"), write_source(&root, "page2.html", 64)).await;
    assert!(page.id().ends_with("-html"));
    // Claude's shape, as the host's ingestion persists it (the session-tool marker stamped): the reference is JSON text inside the tool_result.
    let result = json!({ "htmlRender": { "attachmentId": page.id(), "title": "Chart", "height": 300 }, "message": "Shown." }).to_string();
    let payload = json!({
        "itemType": "mcp_tool_call",
        "status": "completed",
        "data": {
            "toolName": "mcp__orquester__html_render",
            "sessionTool": { "name": "html_render" },
            "result": { "type": "tool_result", "content": [{ "type": "text", "text": result }] },
        },
    });
    append(&store, "t1", vec![created("t1"), activity("render", "html_render", payload)]).await;
    store.drain().await.unwrap();

    // While the fold holds the row, the fold's own scan keeps the page.
    prune(&store, 48.0).await;
    resolves(&store, &page).await;
    is_gone(&store, &orphan_page).await;

    // Push the row well past the 500-row window the fold keeps.
    append(&store, "t1", noise()).await;
    store.drain().await.unwrap();
    prune(&store, 96.0).await;
    resolves(&store, &page).await;

    // A log read that fails partway (EIO) never reads as "nothing names it": the sweep skips the thread instead of deleting the page.
    let failed = Rc::new(std::cell::Cell::new(false));
    let seen = failed.clone();
    let faults = fail_file_calls(move |call, _| {
        (call == "read").then(|| {
            seen.set(true);
            Error::new("EIO: i/o error, read").with_code("EIO")
        })
    });
    prune(&store, 144.0).await;
    drop(faults);
    assert!(failed.get(), "precondition: the log scan hit the failure");
    resolves(&store, &page).await;
}

/// an inline image row's picture stays while its row is held or named in the log
#[rt::test]
async fn inline_image_stays_while_its_row_is_named() {
    let root = temp_root();
    let store = open(&root);
    let image = put(&store, "codex-image.png", Some("image/png"), write_source(&root, "a.png", 64)).await;
    let orphan = put(&store, "codex-image.png", Some("image/png"), write_source(&root, "b.png", 64)).await;
    // A Codex `image_generation` row, as its adapter writes it.
    let payload = json!({
        "itemType": "image_generation",
        "status": "completed",
        "data": { "imageRef": { "images": [{ "attachmentId": image.id(), "mimeType": "image/png", "caption": "a fox" }] } },
    });
    append(&store, "t1", vec![created("t1"), activity("image", "image", payload)]).await;
    store.drain().await.unwrap();

    prune(&store, 48.0).await;
    resolves(&store, &image).await;
    is_gone(&store, &orphan).await;

    // Past the 500-row window the fold keeps, the log's reference still holds it.
    append(&store, "t1", noise()).await;
    store.drain().await.unwrap();
    prune(&store, 96.0).await;
    resolves(&store, &image).await;
}

/// an image an image row shows stays past the fold's window; an image never shown goes
#[rt::test]
async fn shown_image_stays_and_unsent_goes() {
    let root = temp_root();
    let store = open(&root);
    let shown = put(&store, "shot.png", Some("image/png"), write_source(&root, "shot.png", 64)).await;
    let unsent = put(&store, "unsent.png", Some("image/png"), write_source(&root, "unsent.png", 64)).await;
    let result = json!({ "imageRef": { "images": [{ "attachmentId": shown.id(), "mimeType": "image/png" }] }, "shown": 1 }).to_string();
    let payload = json!({
        "itemType": "mcp_tool_call",
        "status": "completed",
        "data": {
            "toolName": "mcp__orquester__show_image",
            "sessionTool": { "name": "show_image" },
            "result": { "type": "tool_result", "content": [{ "type": "text", "text": result }] },
        },
    });
    append(&store, "t1", vec![created("t1"), activity("show", "show_image", payload)]).await;
    store.drain().await.unwrap();

    prune(&store, 48.0).await;
    resolves(&store, &shown).await;
    is_gone(&store, &unsent).await;

    append(&store, "t1", noise()).await;
    store.drain().await.unwrap();
    prune(&store, 96.0).await;
    resolves(&store, &shown).await;
}

/// pruneAttachments sweeps .part files after an hour and pending uploads after a day
#[rt::test]
async fn prune_sweeps_partials_and_pending_uploads() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1")]).await;
    store.drain().await.unwrap();

    let partial = root.write("threads/t1/attachments/upload.part", "x");
    let pending = store.pending_attachments_dir().unwrap();
    let pending_file = path::join(&[&pending, "pending-00000000-0000-4000-8000-000000000001-bin.bin"]);
    sync::mkdir(&pending, rt::fs::MkdirOptions::RECURSIVE).unwrap();
    sync::write_file(&pending_file, "x").unwrap();

    prune_all(&store, 0.5).await;
    assert!(sync::exists(&partial) && sync::exists(&pending_file));
    prune_all(&store, 2.0).await;
    assert!(!sync::exists(&partial), "a .part is stale after an hour");
    assert!(sync::exists(&pending_file));
    prune_all(&store, 48.0).await;
    assert!(!sync::exists(&pending_file), "a pending upload is stale after a day");
}

/// readItem serves the FULL payload, even for a row past the fold's window
#[rt::test]
async fn read_item_serves_the_full_payload() {
    let root = temp_root();
    let store = open(&root);
    let big_output = "y".repeat(40_000);
    let payload = json!({ "itemType": "command_execution", "data": { "rawOutput": { "stdout": big_output } } });
    append(&store, "t1", vec![created("t1"), activity("a-old", "pnpm test", payload)]).await;
    // Push it well past the 500-row retention window the fold keeps.
    append(&store, "t1", noise()).await;
    store.drain().await.unwrap();

    let item = store.read_item("t1", "a-old").await.unwrap();
    let Some(ThreadItem::Activity(item)) = item else { panic!("{item:?} is no activity") };
    assert_eq!(item.payload["data"]["rawOutput"]["stdout"], big_output);
    assert_eq!(store.read_item("t1", "never-written").await.unwrap(), None);
}

// --- regressions ---

/// an unusable thread id is refused before it reaches path.join or rm -rf
#[rt::test]
async fn unusable_thread_id_is_refused() {
    // the host is a separate process with its own trust boundary; one wrong caller would turn a DELETE into an arbitrary recursive
    // delete.
    let root = temp_root();
    let store = open(&root);
    let long = "x".repeat(200);
    for bad in ["../../etc", "a/b", "", ".hidden", "..", long.as_str()] {
        assert_fails(store.delete_thread(bad).await, "unusable thread id");
        assert_fails(store.load_head(bad, LoadHeadOptions::default()).await, "unusable thread id");
    }
}

/// the image cap follows the stored extension, not just the declared mime
#[rt::test]
async fn image_cap_follows_the_stored_extension() {
    // `?name=x.png&type=application/octet-stream` carried 40 MiB in under the 50 MiB FILE limit and was then re-declared `image/png`.
    let root = temp_root();
    let big = write_source(&root, "sneaky.png", 11 * 1024 * 1024);
    assert_fails(open(&root).put_attachment(put_input("sneaky.png", Some("application/octet-stream"), big)).await, "over the");
}

/// 30 days old.
fn make_ancient(file: &str) {
    let ancient = FileTime::date(time::now_ms() - 30 * 24 * 60 * 60 * 1000);
    sync::utimes(file, ancient, ancient).unwrap();
}

/// the host-wide sweep removes stale raw-log files
#[rt::test]
async fn host_wide_sweep_removes_stale_raw_logs() {
    let root = temp_root();
    let store = open(&root);
    append(&store, "t1", vec![created("t1")]).await;
    store.drain().await.unwrap();
    // A stale rotated rung from a thread with no open writer.
    let rung = root.write("threads/t1/raw.ndjson.1", "old\n");
    make_ancient(&rung);

    prune_all(&store, 0.0).await;
    assert!(!sync::exists(&rung), "the sweep must reach raw logs, not just attachments");
}

/// the startup sweep avoids history folds and leaves completed attachments for the deep sweep
#[rt::test]
async fn startup_sweep_leaves_completed_attachments() {
    let root = temp_root();
    // The default clock: the sweep compares real file times.
    let store = create_thread_store(ThreadStoreOptions { clock: None, ..options(&root) });
    let orphan = put(&store, "orphan.bin", None, write_source(&root, "orphan.bin", 8)).await;
    append(&store, "t1", vec![created("t1")]).await;
    store.drain().await.unwrap();

    let partial = root.write("threads/t1/attachments/upload.part", "partial");
    make_ancient(&partial);
    let rung = root.write("threads/t1/raw.ndjson.1", "old\n");
    make_ancient(&rung);

    store.sweep_startup().await.unwrap();

    resolves(&store, &orphan).await;
    assert!(!sync::exists(&partial), "the cheap pass still removes stale partial uploads");
    assert!(!sync::exists(&rung), "the cheap pass still enforces the raw-log ceiling");

    prune(&store, 48.0).await;
    // The scheduled deep pass still collects completed orphans.
    is_gone(&store, &orphan).await;
}
