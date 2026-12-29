//! Port of apps/daemon/src/agent-host/index/indexer.test.ts
//!
//! Events → rows: turn rows, ordinals and byte ranges, message and activity text, markers, idempotency,
//! gaps, reverts and a restart in the middle of a thread; what is in flight across losing the memory (a restart, the LRU); the text cap. A
//! real SQLite file in a temp dir.
use super::super::testing::{
    ActivityInput, AppendedBatch, Draft, LiveTurnInput, TestLog, activity, checkpoint, compaction, created, deleted, delta, done, live_turn,
    replayed_turn, reverted, session, stamp_at, test_logger, turn_start, user_message,
};
use super::super::{IndexedTurn, ObserveInput, SearchInput, SpanningMessage, ThreadIndex, ThreadIndexOptions, create_thread_index};
use super::*;
use ::sqlite::Database;
use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadMessageRole::{self, Assistant, Reasoning};
use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadSessionStatus::{Error as Failed, Ready, Running, Stopped};
use orq_api_agent_chat_13::api_pkg::agent_chat::{CompactionMarkerState, ThreadSearchHit};
use rt::testing::{TempDir, temp_dir};

fn open(file_path: &str) -> Rc<dyn ThreadIndex> {
    create_thread_index(ThreadIndexOptions {
        file_path: file_path.to_owned(),
        logger: test_logger(),
        clock: None,
    })
}

/// The index under test, in a file of its own.
struct Fixture {
    file_path: String,
    index: Rc<dyn ThreadIndex>,
    _dir: TempDir,
}
impl Fixture {
    fn new() -> Self {
        let dir = temp_dir("orq-index-");
        let file_path = dir.join("index.sqlite");
        let index = open(&file_path);
        Self { file_path, index, _dir: dir }
    }
    fn feed(&self, log: &TestLog, batch: AppendedBatch) {
        self.index.observe(ObserveInput {
            meta: IndexedThreadMeta {
                thread_id: log.thread_id.clone(),
                project_path: "/w/p".to_owned(),
                title: "Parser work".to_owned(),
            },
            events: batch.events,
            positions: batch.positions,
        });
    }
    /// `feed(index, log, log.append(...drafts))`.
    fn append(&self, log: &TestLog, drafts: impl IntoIterator<Item = Draft>) {
        self.feed(log, log.append(drafts));
    }
    async fn drain(&self) {
        self.index.drain().await;
    }
    /// A host restart: the file stays, the memory goes.
    fn restart(&mut self) {
        self.index.close();
        self.index = open(&self.file_path);
    }
    #[track_caller]
    fn turn(&self, thread_id: &str, ordinal: i64) -> IndexedTurn {
        self.index.turn_by_ordinal(thread_id, ordinal).unwrap_or_else(|| panic!("no turn {ordinal}"))
    }
    fn search(&self, q: &str, limit: f64) -> Vec<ThreadSearchHit> {
        self.index.search(SearchInput {
            q: q.to_owned(),
            limit,
            project_path: None,
        })
    }
    fn found(&self, q: &str, limit: f64) -> Vec<String> {
        self.search(q, limit).into_iter().map(|hit| hit.id).collect()
    }
    fn cursor(&self, log: &TestLog) -> Option<IndexCursor> {
        self.index.cursor(&log.thread_id)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.index.close();
    }
}

fn whole(log: &TestLog) -> Option<IndexCursor> {
    Some(IndexCursor {
        last_seq: log.last_seq(),
        last_byte: log.size(),
    })
}

/// `liveTurn({ n, prompt })`.
fn live(n: i64, prompt: &str) -> Vec<Draft> {
    live_turn(LiveTurnInput {
        n,
        prompt: prompt.to_owned(),
        ..LiveTurnInput::default()
    })
}

/// `created()` and then a live turn.
fn created_and(rest: impl IntoIterator<Item = Draft>) -> Vec<Draft> {
    std::iter::once(created()).chain(rest).collect()
}

/// An activity with a summary, of a turn or of none.
fn row(id: &str, kind: &str, summary: &str, turn_id: Option<&str>) -> Draft {
    activity(
        id,
        kind,
        ActivityInput {
            summary: Some(summary.to_owned()),
            turn_id: turn_id.map(str::to_owned),
            ..ActivityInput::default()
        },
    )
}

/// Two live turns, appended the way the host appends them.
fn two_live_turns(log: &TestLog) -> Vec<AppendedBatch> {
    let t1 = Some("t1");
    let t2 = Some("t2");
    let ran_tests = ActivityInput {
        summary: Some("Ran tests".to_owned()),
        payload: Some(json!({ "detail": "npm test passed" })),
        turn_id: Some("t1".to_owned()),
        ..ActivityInput::default()
    };
    vec![
        log.append([created()]),                                                                       // 1
        log.append([user_message("u1", "Fix the parser please", None), turn_start("u1", None)]),       // 2, 3
        log.append([session(Running, t1, None)]),                                                      // 4
        log.append([delta("a1", "I will ", t1, Assistant)]),                                           // 5
        log.append([delta("a1", "fix the lexer.", t1, Assistant)]),                                    // 6
        log.append([activity("act1", "tool.completed", ran_tests)]),                                   // 7
        log.append([compaction("cmp1", t1, CompactionMarkerState::Compacted)]),                        // 8
        log.append([done("a1", t1, "", Assistant)]),                                                   // 9
        log.append([session(Ready, None, t1)]),                                                        // 10
        log.append([checkpoint("t1", 1)]),                                                             // 11: the capture lands after the settle
        log.append([user_message("u2", "Now add tests", None), turn_start("u2", None)]),               // 12, 13
        log.append([session(Running, t2, None)]),                                                      // 14
        log.append([done("a2", t2, "Done with the tests", Assistant)]),                                // 15
        log.append([session(Ready, None, t2)]),                                                        // 16
    ]
}

// thread index: observe

/// derives turn rows: ordinals, timestamps, prompt, and byte ranges that tile the log
#[rt::test]
async fn derives_turn_rows_and_byte_ranges_that_tile_the_log() {
    let f = Fixture::new();
    let log = TestLog::default();
    for batch in two_live_turns(&log) {
        f.feed(&log, batch);
    }
    f.drain().await;

    assert_eq!(f.index.total_turns(&log.thread_id), 2);
    let first = f.turn(&log.thread_id, 1);
    let second = f.turn(&log.thread_id, 2);
    let expected = IndexedTurn {
        turn_id: "t1".to_owned(),
        ordinal: 1,
        user_message_id: Some("u1".to_owned()),
        requested_at: stamp_at(3),
        started_at: Some(stamp_at(4)),
        completed_at: Some(stamp_at(10)),
        // Opens at its PROMPT (seq 2), which precedes the turn row (seq 3)…
        first_seq: 2,
        first_byte: log.at(2).byte_offset,
        // …and keeps the checkpoint appended after its settle (seq 11).
        last_seq: 11,
        end_byte: log.at(12).byte_offset,
    };
    assert_eq!(first, expected);
    let expected = IndexedTurn {
        turn_id: "t2".to_owned(),
        ordinal: 2,
        user_message_id: Some("u2".to_owned()),
        requested_at: stamp_at(13),
        started_at: Some(stamp_at(14)),
        completed_at: Some(stamp_at(16)),
        first_seq: 12,
        first_byte: log.at(12).byte_offset,
        last_seq: 16,
        end_byte: log.size(),
    };
    assert_eq!(second, expected);
    assert_eq!(first.end_byte, second.first_byte, "consecutive turns meet exactly");
    assert_eq!(f.index.turn_by_id(&log.thread_id, "t2"), Some(second));
    assert_eq!(f.index.turn_by_id(&log.thread_id, "nope"), None);
    assert_eq!(f.index.turn_by_ordinal(&log.thread_id, 3), None);
    let cursor = IndexCursor {
        last_seq: 16,
        last_byte: log.size(),
    };
    assert_eq!(f.cursor(&log), Some(cursor));
}

/// indexes finished messages and every activity write, with item positions and markers
#[rt::test]
async fn indexes_finished_messages_and_every_activity_write() {
    let f = Fixture::new();
    let log = TestLog::default();
    for batch in two_live_turns(&log) {
        f.feed(&log, batch);
    }
    f.drain().await;

    let prompt = f.search("parser", 10.0).remove(0);
    let mut fields = json::to_value(&prompt);
    json::delete(fields.as_object_mut().unwrap(), "snippet");
    let expected = json!({
        "threadId": log.thread_id,
        "projectPath": "/w/p",
        "title": "Parser work",
        // The prompt was written before its turn existed; the hit names it anyway.
        "turnId": "t1",
        "ordinal": 1,
        "kind": "message",
        "id": "u1",
        "role": "user",
        "activityKind": null,
        "at": stamp_at(2),
        "seq": 2,
    });
    assert_eq!(fields, expected);
    assert!(prompt.snippet.contains("«parser»"));

    let answer = json::to_value(&f.search("lexer", 10.0)[0]);
    assert_eq!(answer["id"], "a1");
    assert_eq!(answer["role"], "assistant");
    assert_eq!(answer["seq"], 9, "indexed when it finished");
    assert_eq!(answer["at"], stamp_at(5), "stamped when it started");
    assert!(answer["snippet"].as_str().unwrap().contains("I will fix the «lexer»"));

    let tool = json::to_value(&f.search("npm", 10.0)[0]);
    assert_eq!(tool["kind"], "activity");
    assert_eq!(tool["id"], "act1");
    assert_eq!(tool["activityKind"], "tool.completed");
    assert_eq!(tool["role"], Value::Null);
    assert_eq!(tool["turnId"], "t1");
    assert_eq!(tool["ordinal"], 1);

    let mut tests = f.found("tests", 10.0);
    tests.sort();
    assert_eq!(tests, ["a2", "act1", "u2"]);
}

/// is idempotent: a replayed batch changes nothing
#[rt::test]
async fn is_idempotent() {
    let f = Fixture::new();
    let log = TestLog::default();
    let batches = two_live_turns(&log);
    for batch in &batches {
        f.feed(&log, batch.clone());
    }
    f.drain().await;
    let before = [f.turn(&log.thread_id, 1), f.turn(&log.thread_id, 2)];

    for batch in batches {
        f.feed(&log, batch);
    }
    f.feed(&log, log.all());
    f.drain().await;

    assert_eq!([f.turn(&log.thread_id, 1), f.turn(&log.thread_id, 2)], before);
    assert_eq!(f.index.total_turns(&log.thread_id), 2);
    assert_eq!(f.search("parser", 10.0).len(), 1);
    let cursor = IndexCursor {
        last_seq: 16,
        last_byte: log.size(),
    };
    assert_eq!(f.cursor(&log), Some(cursor));
}

/// drops a batch that skips ahead of the cursor, and resumes once the hole is filled
#[rt::test]
async fn drops_a_batch_that_skips_ahead_and_resumes_once_the_hole_is_filled() {
    let f = Fixture::new();
    let log = TestLog::default();
    let first = log.append([created(), user_message("u1", "alpha", None)]);
    let hole = log.append([turn_start("u1", None), session(Running, Some("t1"), None)]);
    let ahead = log.append([done("a1", Some("t1"), "bravo", Assistant), session(Ready, None, Some("t1"))]);

    f.feed(&log, first);
    f.feed(&log, ahead.clone());
    f.drain().await;
    let cursor = IndexCursor {
        last_seq: 2,
        last_byte: log.at(3).byte_offset,
    };
    assert_eq!(f.cursor(&log), Some(cursor));
    assert_eq!(f.search("bravo", 5.0), []);

    f.feed(&log, hole);
    f.feed(&log, ahead);
    f.drain().await;
    let cursor = IndexCursor {
        last_seq: 6,
        last_byte: log.size(),
    };
    assert_eq!(f.cursor(&log), Some(cursor));
    assert_eq!(f.search("bravo", 5.0).len(), 1);
    assert_eq!(f.turn(&log.thread_id, 1).first_seq, 2);
}

/// anchors a replayed history turn at its prompt, though its row is minted at its end
#[rt::test]
async fn anchors_a_replayed_history_turn_at_its_prompt() {
    let f = Fixture::new();
    let log = TestLog::default();
    f.append(
        &log,
        [
            created(),
            user_message("hu1", "first question", Some("h1")),             // 2
            done("ha1", Some("h1"), "first answer", Assistant),            // 3
            row("hact1", "tool.completed", "Read a file", Some("h1")),     // 4
            replayed_turn("hu1", "h1", &stamp_at(4)),                      // 5
            user_message("hu2", "second question", Some("h2")),            // 6
            done("ha2", Some("h2"), "second answer", Assistant),           // 7
            replayed_turn("hu2", "h2", &stamp_at(7)),                      // 8
        ],
    );
    f.drain().await;

    let first = f.turn(&log.thread_id, 1);
    let second = f.turn(&log.thread_id, 2);
    assert_eq!(first.turn_id, "h1");
    assert_eq!(first.user_message_id.as_deref(), Some("hu1"));
    assert_eq!(first.completed_at, Some(stamp_at(4)));
    assert_eq!(
        [first.first_seq, first.last_seq, first.first_byte, first.end_byte],
        [2, 5, log.at(2).byte_offset, log.at(6).byte_offset]
    );
    assert_eq!(
        [second.first_seq, second.last_seq, second.first_byte, second.end_byte],
        [6, 8, log.at(6).byte_offset, log.size()]
    );
}

/// follows the fold's text rule: a final text replaces, an empty one keeps, a reopened message continues
#[rt::test]
async fn follows_the_folds_text_rule() {
    let f = Fixture::new();
    let log = TestLog::default();
    f.append(
        &log,
        [
            created(),
            delta("m1", "draft wording", None, Assistant),
            done("m1", None, "polished wording", Assistant),
            done("m2", None, "Hello", Assistant),
            delta("m2", " world", None, Assistant),
            done("m2", None, "", Assistant),
            done("m3", None, "", Assistant),
            delta("r1", "thinking very hard", None, Reasoning),
            done("r1", None, "", Reasoning),
        ],
    );
    f.drain().await;

    assert_eq!(f.search("draft", 5.0), []);
    assert_eq!(f.found("polished", 5.0), ["m1"]);
    let world = f.search("world", 5.0);
    assert_eq!(world.iter().map(|hit| hit.id.as_str()).collect::<Vec<_>>(), ["m2"]);
    assert!(world[0].snippet.contains("Hello «world»"));
    assert_eq!(f.search("Hello", 5.0).len(), 1);
    assert_eq!(f.search("thinking", 5.0)[0].role, Some(ThreadMessageRole::Reasoning));
}

/// keeps the last searchable write of an activity
#[rt::test]
async fn keeps_the_last_searchable_write_of_an_activity() {
    let f = Fixture::new();
    let log = TestLog::default();
    let written = |kind: &str, summary: &str, payload: Value| {
        let input = ActivityInput {
            summary: Some(summary.to_owned()),
            payload: Some(payload),
            ..ActivityInput::default()
        };
        activity("x1", kind, input)
    };
    f.append(
        &log,
        [
            created(),
            written("tool.started", "Running build", json!({ "detail": "tsc -p" })),
            written("tool.completed", "Build finished", json!({ "detail": "no errors", "title": "Build" })),
        ],
    );
    f.drain().await;

    assert_eq!(f.search("Running", 5.0), []);
    let build = f.search("finished errors", 5.0).remove(0);
    assert_eq!(build.id, "x1");
    assert_eq!(build.activity_kind.as_deref(), Some("tool.completed"));
    assert_eq!(build.seq, 3);
}

/// a hidden goal progress row keeps its place in the log but never reaches the search
#[rt::test]
async fn a_hidden_goal_progress_row_never_reaches_the_search() {
    // Every progress row reads "Goal progress": indexing them flooded the palette's search. Its POSITION is still indexed (history pages
    // walk rows by it), and its one stable id moves to the latest write, as any row replaced in place does.
    let f = Fixture::new();
    let log = TestLog::default();
    let goal_row = |id: &str, change: &str, rounds: i64| {
        let summary = if change == "progress" { "Goal progress" } else { "Goal set: Ship the parser rewrite" };
        let input = ActivityInput {
            summary: Some(summary.to_owned()),
            payload: Some(json!({
                "goal": { "objective": "Ship the parser rewrite", "status": "active", "rounds": rounds },
                "change": change,
            })),
            ..ActivityInput::default()
        };
        activity(id, "goal.updated", input)
    };
    f.append(
        &log,
        [
            created(),
            goal_row("g-set", "set", 0),
            goal_row("goal-progress:t1", "progress", 1),
            goal_row("goal-progress:t1", "progress", 2),
        ],
    );
    f.drain().await;

    assert_eq!(f.search("progress", 5.0), []);
    let position = f.index.item_position(&log.thread_id, "goal-progress:t1").map(|position| (position.seq, position.byte_offset));
    assert_eq!(position, Some((4, log.at(4).byte_offset)), "its latest write");
    assert_eq!(f.found("parser rewrite", 5.0)[0], "g-set", "only the row the timeline shows is searchable");
}

/// a revert drops the removed turns and everything from their first line on, and closes every range
#[rt::test]
async fn a_revert_drops_the_removed_turns_and_closes_every_range() {
    let mut f = Fixture::new();
    let log = TestLog::default();
    f.append(&log, [created()]);
    f.append(&log, live(1, "prompt alpha"));
    let second_start = log.last_seq() + 1;
    let second = LiveTurnInput {
        n: 2,
        prompt: "prompt bravo".to_owned(),
        extra: vec![compaction("cmp2", Some("t2"), CompactionMarkerState::Compacted)],
        ..LiveTurnInput::default()
    };
    f.append(&log, live_turn(second));
    f.append(&log, live(3, "prompt charlie"));
    f.drain().await;
    let first_before = f.turn(&log.thread_id, 1);
    assert_eq!(first_before.end_byte, log.at(second_start).byte_offset);
    assert!(!f.index.rewindable(&log.thread_id, &first_before), "a compaction lies after it");

    let revert = log.append([reverted(1)]);
    let revert_seq = revert.events[0].seq;
    f.feed(&log, revert);
    f.append(&log, [row("after", "info", "Rewound the thread", None)]);
    f.drain().await;

    assert_eq!(f.index.total_turns(&log.thread_id), 1);
    assert_eq!(f.index.turn_by_id(&log.thread_id, "t2"), None);
    assert_eq!(f.turn(&log.thread_id, 1), first_before, "the survivor keeps its bytes");
    assert!(f.index.rewindable(&log.thread_id, &first_before), "the compaction went with t2");
    assert_eq!(f.search("bravo", 5.0), []);
    assert_eq!(f.search("charlie", 5.0), []);
    assert_eq!(f.search("alpha", 5.0).len(), 1);
    let rewound = f.search("Rewound", 5.0);
    assert_eq!(rewound.len(), 1, "rows after the revert are indexed");
    assert_eq!(rewound[0].ordinal, None);

    // A restart right here must not reopen the survivor either.
    f.restart();
    let fourth_start = log.last_seq() + 1;
    f.append(&log, live(4, "prompt delta"));
    f.drain().await;

    assert_eq!(f.turn(&log.thread_id, 1), first_before);
    let fourth = f.turn(&log.thread_id, 2);
    assert_eq!(fourth.turn_id, "t4");
    assert_eq!(fourth.first_seq, fourth_start);
    assert!(fourth.first_byte > log.at(revert_seq).byte_offset, "the revert is nobody's");
    assert_eq!(fourth.end_byte, log.size());
}

/// a revert keeps the rows of a resumed thread's live turn, written after the replayed turns it removes
#[rt::test]
async fn a_revert_keeps_the_rows_of_a_resumed_threads_live_turn() {
    let f = Fixture::new();
    let log = TestLog::default();
    let command = |id: &str, turn_id: &str| row(id, "tool.completed", &format!("Ran {id}"), Some(turn_id));
    f.append(
        &log,
        [
            created(), // 1
            // Requested before the replay, so the fold numbers t1 first.
            user_message("u1", "live question", None),                  // 2
            turn_start("u1", None),                                     // 3
            user_message("hu1", "old question", Some("h1")),            // 4
            done("ha1", Some("h1"), "replayed answer", Assistant),      // 5
            command("old", "h1"),                                       // 6
            replayed_turn("hu1", "h1", &stamp_at(7)),                   // 7
            session(Running, Some("t1"), None),                         // 8
            done("a1", Some("t1"), "live answer", Assistant),           // 9
            command("live", "t1"),                                      // 10
            session(Ready, None, Some("t1")),                           // 11
            user_message("u2", "next question", None),                  // 12
            turn_start("u2", None),                                     // 13
            session(Running, Some("t2"), None),                         // 14
            done("a2", Some("t2"), "next answer", Assistant),           // 15
            command("late", "t1"),                                      // 16: stretches t1 over t2
            session(Ready, None, Some("t2")),                           // 17
            reverted(1),                                                // 18
        ],
    );
    f.drain().await;

    assert_eq!(f.found("answer", 5.0), ["a1"]);
    assert_eq!(f.found("Ran", 5.0), ["live"]);
    assert_eq!(f.index.item_position(&log.thread_id, "live").map(|position| position.seq), Some(10));
    let kept = f.turn(&log.thread_id, 1);
    assert_eq!(kept.turn_id, "t1");
    assert_eq!([kept.first_seq, kept.last_seq], [8, 11]);
    assert_eq!(kept.end_byte, log.at(12).byte_offset, "and its range ends where the next removed turn began");
}

/// thread.deleted removes every row of the thread
#[rt::test]
async fn thread_deleted_removes_every_row_of_the_thread() {
    let f = Fixture::new();
    let log = TestLog::default();
    let other = TestLog::new("thread-2");
    f.append(&log, created_and(live(1, "doomed words")));
    f.append(&other, created_and(live(1, "surviving words")));
    f.append(&log, [deleted()]);
    f.drain().await;

    assert_eq!(f.cursor(&log), None);
    assert_eq!(f.index.total_turns(&log.thread_id), 0);
    let threads: Vec<String> = f.search("words", 5.0).into_iter().map(|hit| hit.thread_id).collect();
    assert_eq!(threads, ["thread-2"]);
}

/// a restart mid-turn resumes the open turn from its rows
#[rt::test]
async fn a_restart_mid_turn_resumes_the_open_turn_from_its_rows() {
    let mut f = Fixture::new();
    let single = TestLog::default();
    let mut drafts = created_and(live(1, "one"));
    drafts.extend(live(2, "two"));
    // Split after turn 2's answer finished, before its settle and checkpoint.
    let rest = drafts.split_off(drafts.len() - 2);
    let before = single.append(drafts);
    let after = single.append(rest);

    f.feed(&single, before);
    f.drain().await;
    f.restart();
    f.feed(&single, after);
    f.drain().await;

    let first = f.turn(&single.thread_id, 1);
    let second = f.turn(&single.thread_id, 2);
    assert_eq!((first.turn_id.as_str(), first.first_seq, first.last_seq), ("t1", 2, 9));
    assert_eq!((second.turn_id.as_str(), second.first_seq, second.last_seq), ("t2", 10, 17));
    assert_eq!(first.end_byte, second.first_byte);
    assert_eq!(second.end_byte, single.size());
}

/// a message's first line survives a restart in the middle of its stream
#[rt::test]
async fn a_messages_first_line_survives_a_restart_in_the_middle_of_its_stream() {
    let mut f = Fixture::new();
    let log = TestLog::default();
    let t1 = Some("t1");
    f.append(&log, [created(), user_message("u1", "go", None), turn_start("u1", None)]);
    f.append(&log, [session(Running, t1, None), delta("m1", "before the restart ", t1, Assistant)]);
    f.drain().await;
    f.restart();
    f.append(&log, [delta("m1", "after it", t1, Assistant), done("m1", t1, "", Assistant)]);
    f.drain().await;

    let expected = SpanningMessage {
        message_id: "m1".to_owned(),
        first_seq: 5,
        first_byte: log.at(5).byte_offset,
        last_seq: 7,
    };
    assert_eq!(f.index.messages_spanning(&log.thread_id, 6), [expected]);
}

/// a turn the provider never started leaves its rows with the turn before it
#[rt::test]
async fn a_turn_the_provider_never_started_leaves_its_rows_with_the_turn_before_it() {
    let f = Fixture::new();
    let log = TestLog::default();
    f.append(&log, created_and(live(1, "works")));
    // A send the provider refused: its row never gets a turn id.
    f.append(&log, [user_message("u-failed", "refused words", None), turn_start("u-failed", None)]);
    f.append(&log, [session(Failed, None, None)]);
    f.append(&log, [session(Ready, None, None)]);
    let third_start = log.last_seq() + 1;
    f.append(&log, live(2, "works again"));
    f.drain().await;

    assert_eq!(f.index.total_turns(&log.thread_id), 2);
    assert_eq!(f.turn(&log.thread_id, 1).end_byte, log.at(third_start).byte_offset);
    assert_eq!(f.turn(&log.thread_id, 2).first_seq, third_start);
    assert_eq!(f.search("refused", 5.0)[0].turn_id, None);
}

// thread index: page ranges. What a history page reads: `[turn.first_byte, turn.end_byte)` of the log

fn page(log: &TestLog, of: &IndexedTurn) -> Vec<Rc<DomainEvent>> {
    log.slice(of.first_byte, of.end_byte)
}

fn holds_prompt(events: &[Rc<DomainEvent>], message_id: &str) -> bool {
    let mut messages = events.iter().filter_map(|event| event.as_message_sent());
    messages.any(|event| event.payload.role == ThreadMessageRole::User && event.payload.message_id == message_id)
}

fn holds_diff(events: &[Rc<DomainEvent>], turn_id: &str) -> bool {
    let mut diffs = events.iter().filter_map(|event| event.as_turn_diff_completed());
    diffs.any(|event| event.payload.turn_id.as_deref() == Some(turn_id))
}

/// a capture that lands after the next turn began still falls inside its turn: ranges overlap
#[rt::test]
async fn a_capture_that_lands_after_the_next_turn_began_still_falls_inside_its_turn() {
    let mut f = Fixture::new();
    let log = TestLog::default();
    f.append(&log, [created()]); // 1
    f.append(&log, [user_message("u1", "first", None), turn_start("u1", None)]); // 2, 3
    f.append(&log, [session(Running, Some("t1"), None)]); // 4
    f.append(&log, [done("a1", Some("t1"), "answer one", Assistant)]); // 5
    f.append(&log, [session(Ready, None, Some("t1"))]); // 6
    // The user is quicker than the turn-end capture.
    f.append(&log, [user_message("u2", "second", None), turn_start("u2", None)]); // 7, 8
    f.append(&log, [session(Running, Some("t2"), None)]); // 9
    f.append(&log, [checkpoint("t1", 1)]); // 10: names t1
    f.append(&log, [row("cap-1", "checkpoint.captured", "Checkpoint", Some("t1"))]); // 11: names t1
    f.append(&log, [done("a2", Some("t2"), "answer two", Assistant)]); // 12
    f.append(&log, [session(Ready, None, Some("t2"))]); // 13
    f.append(&log, [checkpoint("t2", 2)]); // 14
    f.drain().await;

    let first = f.turn(&log.thread_id, 1);
    let second = f.turn(&log.thread_id, 2);
    assert_eq!([first.first_seq, first.last_seq], [2, 11]);
    assert_eq!(first.end_byte, log.end_of(11));
    assert_eq!([second.first_seq, second.last_seq], [7, 14]);
    assert!(first.end_byte > second.first_byte, "the late rows overlap turn 2's range");

    let first_page = page(&log, &first);
    assert!(holds_prompt(&first_page, "u1"), "turn 1's page holds its prompt");
    assert!(holds_diff(&first_page, "t1"), "turn 1's page holds its late diff");
    let mut rows = first_page.iter().filter_map(|event| event.as_activity_appended());
    assert!(rows.any(|event| event.payload.activity.id == "cap-1"), "turn 1's page holds its late capture row");
    let second_page = page(&log, &second);
    assert!(holds_prompt(&second_page, "u2"), "turn 2's page holds its prompt");
    assert!(holds_diff(&second_page, "t2"), "turn 2's page holds its diff");

    // Restart: the overlap and the open turn come back from the rows.
    f.restart();
    f.append(&log, [checkpoint("t1", 1)]); // 15: t1 again, still close by
    f.drain().await;
    assert_eq!(f.turn(&log.thread_id, 1).last_seq, 15);
    assert_eq!(f.turn(&log.thread_id, 2).last_seq, 15, "the open turn grows too");
}

/// a capture that lands between the next prompt and the next turn's start stays with its turn
#[rt::test]
async fn a_capture_between_the_next_prompt_and_the_next_turns_start_stays_with_its_turn() {
    let f = Fixture::new();
    let log = TestLog::default();
    f.append(&log, [created()]); // 1
    f.append(&log, [user_message("u1", "first", None), turn_start("u1", None)]); // 2, 3
    f.append(&log, [session(Running, Some("t1"), None)]); // 4
    f.append(&log, [done("a1", Some("t1"), "answer one", Assistant)]); // 5
    f.append(&log, [session(Ready, None, Some("t1"))]); // 6
    f.append(&log, [user_message("u2", "second", None), turn_start("u2", None)]); // 7, 8: pending
    f.append(&log, [checkpoint("t1", 1)]); // 9: t1 is still the open turn
    f.append(&log, [row("cap-1", "checkpoint.captured", "Checkpoint", Some("t1"))]); // 10
    f.append(&log, [session(Running, Some("t2"), None)]); // 11: t2 starts: t1 is cut back…
    f.append(&log, [done("a2", Some("t2"), "answer two", Assistant), session(Ready, None, Some("t2"))]); // 12, 13
    f.drain().await;

    let first = f.turn(&log.thread_id, 1);
    let second = f.turn(&log.thread_id, 2);
    // …to its last own row, not to turn 2's prompt.
    assert_eq!([first.last_seq, first.end_byte], [10, log.end_of(10)]);
    assert_eq!([second.first_seq, second.first_byte], [7, log.at(7).byte_offset]);
    let first_page = page(&log, &first);
    assert!(holds_prompt(&first_page, "u1"), "turn 1's page holds its prompt");
    assert!(holds_diff(&first_page, "t1"), "turn 1's page holds its diff");
    assert!(holds_prompt(&page(&log, &second), "u2"), "turn 2's page holds its prompt");
}

/// an unknown prompt starts the turn at its row; a turn adopted from a session-set at that event
#[rt::test]
async fn an_unknown_prompt_starts_the_turn_at_its_row() {
    let f = Fixture::new();
    let log = TestLog::default();
    f.append(
        &log,
        [
            created(),                                        // 1
            turn_start("never-sent", None),                   // 2
            session(Running, Some("t1"), None),               // 3
            done("a1", Some("t1"), "one", Assistant),         // 4
            session(Ready, None, Some("t1")),                 // 5
            // A continuation after a restart: no command, no pending row.
            session(Running, Some("t-cont"), None),           // 6
            done("a2", Some("t-cont"), "continued", Assistant), // 7
            session(Ready, None, Some("t-cont")),             // 8
        ],
    );
    f.drain().await;

    let first = f.turn(&log.thread_id, 1);
    let continued = f.turn(&log.thread_id, 2);
    assert_eq!(first.turn_id, "t1");
    assert_eq!([first.first_seq, first.first_byte], [2, log.at(2).byte_offset]);
    assert_eq!(first.end_byte, log.at(6).byte_offset);
    assert_eq!(continued.turn_id, "t-cont");
    assert_eq!(continued.user_message_id, None);
    assert_eq!([continued.first_seq, continued.first_byte], [6, log.at(6).byte_offset]);
}

/// nothing extends a range across a revert — not even a late event naming the turn
#[rt::test]
async fn nothing_extends_a_range_across_a_revert() {
    let mut f = Fixture::new();
    let log = TestLog::default();
    f.append(&log, created_and(live(1, "one")));
    f.append(&log, live(2, "two"));
    f.drain().await;
    let before = f.turn(&log.thread_id, 1);

    f.append(&log, [reverted(1)]);
    f.append(&log, [checkpoint("t1", 1)]);
    f.drain().await;
    // …and the seal survives a restart.
    f.restart();
    f.append(&log, [row("late", "checkpoint.captured", "Late", Some("t1"))]);
    f.drain().await;

    let after = f.turn(&log.thread_id, 1);
    assert_eq!(after, before);
    assert!(!page(&log, &after).iter().any(|event| event.as_reverted().is_some()), "no page ever folds the revert");
}

/// a revert clips a surviving turn at the cut: a late event's stretch never brings the removed turns back
#[rt::test]
async fn a_revert_clips_a_surviving_turn_at_the_cut() {
    let mut f = Fixture::new();
    let log = TestLog::default();
    f.append(&log, [created()]); // 1
    f.append(&log, [user_message("u1", "first", None), turn_start("u1", None)]); // 2, 3
    f.append(&log, [session(Running, Some("t1"), None)]); // 4
    f.append(&log, [done("a1", Some("t1"), "answer one", Assistant)]); // 5
    f.append(&log, [session(Ready, None, Some("t1"))]); // 6
    f.append(&log, [user_message("u2", "second", None), turn_start("u2", None)]); // 7, 8
    f.append(&log, [session(Running, Some("t2"), None)]); // 9
    f.append(&log, [done("a2", Some("t2"), "answer two", Assistant)]); // 10
    // A call a background agent started in t1 completes now, stamped with the turn it started in: a late reference, which stretches t1 over
    // t2.
    let late = ActivityInput {
        summary: Some("Command run".to_owned()),
        turn_id: Some("t1".to_owned()),
        agent_id: Some("agent-1".to_owned()),
        ..ActivityInput::default()
    };
    f.append(&log, [activity("late", "tool.completed", late)]); // 11
    f.append(&log, [session(Ready, None, Some("t2"))]); // 12
    f.drain().await;
    let second = f.turn(&log.thread_id, 2);
    assert_eq!(f.turn(&log.thread_id, 1).last_seq, 11, "stretched over t2's first lines");

    f.append(&log, [reverted(1)]); // 13
    f.drain().await;
    let first = f.turn(&log.thread_id, 1);
    assert_eq!(
        [first.first_seq, first.last_seq, first.first_byte, first.end_byte],
        [2, 6, log.at(2).byte_offset, second.first_byte],
        "t1 ends where t2 began"
    );
    let kept = page(&log, &first);
    assert!(holds_prompt(&kept, "u1"), "t1's page still holds its own prompt");
    let from_second: Vec<i64> = kept.iter().map(|event| event.seq).filter(|seq| *seq >= second.first_seq).collect();
    assert!(from_second.is_empty(), "and nothing from t2's first line on: {from_second:?}");

    // The clip is the stored row: a restart reads it back, and the seal holds.
    f.restart();
    f.append(&log, [row("later", "checkpoint.captured", "Late", Some("t1"))]); // 14
    f.drain().await;
    assert_eq!(f.turn(&log.thread_id, 1), first);
}

/// a late event far past the next turn's start does not stretch the earlier turn
#[rt::test]
async fn a_late_event_far_past_the_next_turns_start_does_not_stretch_the_earlier_turn() {
    let f = Fixture::new();
    let log = TestLog::default();
    let first = LiveTurnInput {
        n: 1,
        prompt: "one".to_owned(),
        checkpoint: Some(false),
        ..LiveTurnInput::default()
    };
    // More than the bound of log between turn 2's prompt and the late row.
    let filler = "filler ".repeat((2 * 1024 * 1024usize).div_ceil(7) + 1);
    let mut drafts = created_and(live_turn(first));
    drafts.extend([
        user_message("u2", "two", None),
        turn_start("u2", None),
        session(Running, Some("t2"), None),
        done("big", Some("t2"), &filler, Assistant),
        row("bg", "task.progress", "Background task still running", Some("t1")),
    ]);
    f.append(&log, drafts);
    f.drain().await;

    let first = f.turn(&log.thread_id, 1);
    let second = f.turn(&log.thread_id, 2);
    assert_eq!(first.end_byte, second.first_byte, "no overlap past the bound");
    assert_eq!(second.end_byte, log.size());
}

// thread index: in-flight turns across a memory loss. What the memory held that no `turns` row can

fn write_inflight(file_path: &str, thread_id: &str, value: SqlValue) {
    let db = Database::new(file_path).unwrap();
    db.prepare("UPDATE threads SET inflight = ? WHERE thread_id = ?").unwrap().run((value, thread_id)).unwrap();
    db.close().unwrap();
}

/// a restart between a turn's request and its adoption keeps the turn at its prompt
#[rt::test]
async fn a_restart_between_a_turns_request_and_its_adoption_keeps_the_turn_at_its_prompt() {
    let mut f = Fixture::new();
    let log = TestLog::default();
    f.append(&log, created_and(live(1, "first words")));
    let request = log.append([user_message("u2", "second words", None), turn_start("u2", None)]);
    let prompt_seq = request.events[0].seq;
    f.feed(&log, request);
    f.drain().await;

    f.restart();
    f.append(
        &log,
        [
            session(Running, Some("t2"), None),
            done("a2", Some("t2"), "second answer", Assistant),
            session(Ready, None, Some("t2")),
            checkpoint("t2", 2),
        ],
    );
    f.drain().await;

    let first = f.turn(&log.thread_id, 1);
    let second = f.turn(&log.thread_id, 2);
    assert_eq!(second.turn_id, "t2");
    assert_eq!(second.user_message_id.as_deref(), Some("u2"), "adopted, not minted at the session-set");
    assert_eq!([second.first_seq, second.first_byte], [prompt_seq, log.at(prompt_seq).byte_offset]);
    assert_eq!(first.end_byte, log.at(prompt_seq).byte_offset, "turn 1 stops at turn 2's prompt");
    assert!(!holds_prompt(&page(&log, &first), "u2"), "turn 1's page does not swallow it");
    assert!(holds_prompt(&page(&log, &second), "u2"));
}

/// a prompt remembered before a restart still anchors the turn that claims it after
#[rt::test]
async fn a_prompt_remembered_before_a_restart_still_anchors_the_turn_that_claims_it_after() {
    let mut f = Fixture::new();
    let log = TestLog::default();
    // A replayed history turn: its prompt comes long before its row, minted at its end.
    f.append(
        &log,
        [created(), user_message("hu1", "old question", Some("h1")), done("ha1", Some("h1"), "old answer", Assistant)],
    );
    f.drain().await;

    f.restart();
    f.append(&log, [replayed_turn("hu1", "h1", &stamp_at(3))]);
    f.drain().await;

    let only = f.turn(&log.thread_id, 1);
    assert_eq!(only.user_message_id.as_deref(), Some("hu1"));
    assert_eq!([only.first_seq, only.first_byte], [2, log.at(2).byte_offset]);
}

/// queued turns survive restarts in order, and each adoption takes the oldest
#[rt::test]
async fn queued_turns_survive_restarts_in_order() {
    let mut f = Fixture::new();
    let log = TestLog::default();
    f.append(&log, created_and(live(1, "first")));
    let second = log.append([user_message("u2", "second", None), turn_start("u2", None)]);
    let third = log.append([user_message("u3", "third", None), turn_start("u3", None)]);
    let (second_seq, third_seq) = (second.events[0].seq, third.events[0].seq);
    f.feed(&log, second);
    f.feed(&log, third);
    f.drain().await;

    f.restart();
    f.append(&log, [session(Running, Some("t2"), None)]);
    f.drain().await;
    let adopted = f.turn(&log.thread_id, 2);
    assert_eq!(adopted.turn_id, "t2");
    assert_eq!(adopted.user_message_id.as_deref(), Some("u2"));
    assert_eq!(adopted.first_seq, second_seq);

    // The one still queued survives a second loss too.
    f.restart();
    f.append(
        &log,
        [
            done("a2", Some("t2"), "second answer", Assistant),
            session(Running, Some("t3"), None),
            done("a3", Some("t3"), "third answer", Assistant),
            session(Ready, None, Some("t3")),
        ],
    );
    f.drain().await;
    let next = f.turn(&log.thread_id, 3);
    assert_eq!(next.turn_id, "t3");
    assert_eq!(next.user_message_id.as_deref(), Some("u3"));
    assert_eq!(next.first_seq, third_seq);
}

/// a turn requested before a replayed history keeps its place among the replayed turns
#[rt::test]
async fn a_turn_requested_before_a_replayed_history_keeps_its_place() {
    let mut f = Fixture::new();
    let log = TestLog::default();
    // A resumed thread's first prompt is committed before the session that replays the provider's history has opened.
    f.append(&log, [created(), user_message("u1", "live question", None), turn_start("u1", None)]);
    f.append(
        &log,
        [
            user_message("hu1", "old question", Some("h1")),
            done("ha1", Some("h1"), "old answer", Assistant),
            replayed_turn("hu1", "h1", &stamp_at(5)),
            user_message("hu2", "older question", Some("h2")),
            done("ha2", Some("h2"), "older answer", Assistant),
            replayed_turn("hu2", "h2", &stamp_at(8)),
        ],
    );
    f.drain().await;

    f.restart();
    f.append(
        &log,
        [
            session(Running, Some("t1"), None),
            done("a1", Some("t1"), "live answer", Assistant),
            session(Ready, None, Some("t1")),
        ],
    );
    f.drain().await;

    // The fold numbers the adopted turn FIRST (it was requested first) and `/revert` counts that way; appended after the history, every
    // ordinal would be off by one.
    assert_eq!([1, 2, 3].map(|ordinal| f.turn(&log.thread_id, ordinal).turn_id), ["t1", "h1", "h2"]);
}

/// a turn that settled without ever starting is not kept, and moves no ordinal or range
#[rt::test]
async fn a_turn_that_settled_without_ever_starting_is_not_kept() {
    let mut f = Fixture::new();
    let log = TestLog::default();
    f.append(&log, created_and(live(1, "works")));
    f.append(&log, [user_message("u-stopped", "stopped words", None), turn_start("u-stopped", None)]);
    // Stopped before the provider started it: the pending row folds to interrupted.
    f.append(&log, [session(Stopped, None, None)]);
    f.drain().await;

    f.restart();
    f.append(&log, std::iter::once(session(Ready, None, None)).chain(live(2, "works again")));
    f.drain().await;

    assert_eq!(f.index.total_turns(&log.thread_id), 2);
}

/// an in-flight state that does not read back is ignored whole: an empty one, never a crash
#[rt::test]
async fn an_in_flight_state_that_does_not_read_back_is_ignored_whole() {
    /// What this build writes for the log below, for the variants to break one field of.
    fn valid(log: &TestLog, prompt_seq: i64) -> Value {
        json!({
            "pending": [{
                "startedBefore": 1,
                "requestedAt": stamp_at(prompt_seq + 1),
                "userMessageId": "u2",
                "span": {
                    "firstSeq": prompt_seq,
                    "firstByte": log.at(prompt_seq).byte_offset,
                    "lastSeq": prompt_seq + 1,
                    "endByte": log.end_of(prompt_seq + 1),
                },
            }],
            "prompts": [],
        })
    }
    fn with_turn(mut state: Value, key: &str, value: Value) -> SqlValue {
        state["pending"][0][key] = value;
        json::stringify(&state).into()
    }
    fn with_span(mut state: Value, key: &str, value: Value) -> SqlValue {
        state["pending"][0]["span"][key] = value;
        json::stringify(&state).into()
    }
    type Corrupt = fn(Value, &TestLog) -> SqlValue;
    let variants: [(&str, Corrupt); 11] = [
        ("not JSON", |_, _| r#"{"pending": ["#.into()),
        ("not an object", |_, _| "[]".into()),
        ("not text at all", |_, _| br#"{"pending":[],"prompts":[]}"#.to_vec().into()),
        ("no arrays", |_, _| r#"{"pending": {}, "prompts": []}"#.into()),
        ("a count of the wrong type", |state, _| with_turn(state, "startedBefore", json!("1"))),
        ("a negative count", |state, _| with_turn(state, "startedBefore", json!(-1))),
        ("an empty prompt id", |state, _| with_turn(state, "userMessageId", json!(""))),
        ("a span past the cursor", |state, log| with_span(state, "lastSeq", json!(log.last_seq() + 1))),
        ("a span that ends before it starts", |state, _| with_span(state, "endByte", json!(0))),
        ("pending turns out of order", |mut state, _| {
            let mut second = state["pending"][0].clone();
            second["startedBefore"] = json!(0);
            state["pending"].as_array_mut().unwrap().push(second);
            json::stringify(&state).into()
        }),
        ("a prompt with no id", |mut state, _| {
            state["prompts"] = json!([{ "seq": 2, "byteOffset": 0 }]);
            json::stringify(&state).into()
        }),
    ];

    let mut f = Fixture::new();
    for (name, corrupt) in variants {
        let log = TestLog::new(&format!("corrupt {name}"));
        f.append(&log, created_and(live(1, "first")));
        let request = log.append([user_message("u2", "second", None), turn_start("u2", None)]);
        let prompt_seq = request.events[0].seq;
        f.feed(&log, request);
        f.drain().await;
        f.index.close();
        write_inflight(&f.file_path, &log.thread_id, corrupt(valid(&log, prompt_seq), &log));

        f.index = open(&f.file_path);
        let adoption = log.append([session(Running, Some("t2"), None), done("a2", Some("t2"), "answer", Assistant)]);
        let adoption_seq = adoption.events[0].seq;
        f.feed(&log, adoption);
        f.drain().await;

        // Exactly what the index did before the column existed: the adoption found no pending row, so the fold minted the turn at the
        // session-set.
        let second = f.index.turn_by_ordinal(&log.thread_id, 2).unwrap_or_else(|| panic!("{name}: the batch applied"));
        assert_eq!(second.turn_id, "t2", "{name}");
        assert_eq!(second.user_message_id, None, "{name}");
        assert_eq!(second.first_seq, adoption_seq, "{name}");
        assert_eq!(f.cursor(&log), whole(&log), "{name}");
    }
}

// thread index: resident threads. The LRU over the per-thread memory

/// never drops a thread with a turn not started yet or a message mid-stream, however many pass
#[rt::test]
async fn never_drops_a_thread_with_a_turn_not_started_yet_or_a_message_mid_stream() {
    let f = Fixture::new();
    let t1 = Some("t1");
    let waiting = TestLog::new("waiting");
    let streaming = TestLog::new("streaming");
    let first = LiveTurnInput {
        n: 1,
        prompt: "go".to_owned(),
        checkpoint: Some(false),
        ..LiveTurnInput::default()
    };
    f.append(&waiting, created_and(live_turn(first)));
    f.append(&waiting, [user_message("u2", "go on", None), turn_start("u2", None)]);
    // Names turn 1 past turn 2's prompt, which only the memory remembers.
    f.append(&waiting, [checkpoint("t1", 1)]);
    let checkpoint_seq = waiting.last_seq();
    f.append(
        &streaming,
        [
            created(),
            user_message("u1", "go", None),
            turn_start("u1", None),
            session(Running, t1, None),
            delta("a1", "a streamed ans", t1, Assistant),
        ],
    );
    for n in 0..48 {
        f.append(&TestLog::new(&format!("quiet-{n}")), created_and(live(1, "quiet")));
    }
    for n in 0..16 {
        f.append(&TestLog::new(&format!("busy-{n}")), [created(), user_message("u1", "go", None), turn_start("u1", None)]);
    }
    f.drain().await;
    f.append(&streaming, [delta("a1", "wer", t1, Assistant), done("a1", t1, "", Assistant)]);
    f.append(&waiting, [session(Running, Some("t2"), None)]);
    f.drain().await;
    assert_eq!(f.found("streamed answer", 5.0), ["a1"]);
    assert_eq!(f.turn("waiting", 1).last_seq, checkpoint_seq, "turn 1 keeps its late checkpoint");
    assert_eq!(f.turn("waiting", 2).user_message_id.as_deref(), Some("u2"));
}

// thread index: text cap

/// never indexes half a surrogate pair — not even one a chunk boundary split at the cap
#[rt::test]
async fn never_indexes_half_a_surrogate_pair() {
    const MAX: usize = 131_072;
    let prefix = format!("{}needle ", "x ".repeat((MAX - 8) / 2));
    // Two UTF-16 code units: a high surrogate, then a low one.
    let pair = "😀";
    let f = Fixture::new();
    let log = TestLog::default();
    let summary = ActivityInput {
        summary: Some(format!("{prefix}{pair}")),
        ..ActivityInput::default()
    };
    f.append(
        &log,
        [
            created(),
            // Whole: the final text runs past the cap, a pair straddling it.
            done("whole", None, &format!("{prefix}{pair} excluded"), Assistant),
            // Streamed: the first chunk fills the cap with the pair's HIGH half; the low half opens the next chunk.
            delta("streamed", &format!("{prefix}{}", str16::char_at(pair, 0)), None, Assistant),
            delta("streamed", &format!("{} excluded", str16::char_at(pair, 1)), None, Assistant),
            done("streamed", None, "", Assistant),
            activity("act", "tool.completed", summary),
        ],
    );
    f.drain().await;
    let hits = f.search("needle", 5.0);
    let mut ids: Vec<&str> = hits.iter().map(|hit| hit.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["act", "streamed", "whole"]);
    for hit in &hits {
        assert!(!hit.snippet.contains('\u{fffd}'), "{}", hit.id);
        assert!(!hit.snippet.contains(pair), "{}", hit.id);
    }
    assert_eq!(f.search("excluded", 5.0), []);
}
