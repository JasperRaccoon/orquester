//! Port of apps/daemon/src/mcp/history.integration.test.ts
//!
//! The MCP's older-history walk (`history.rs`) against the REAL orchestrator's `read_history`: its block planning, the `turns` soft cap
//! (`cap_turn_of`), the cursors it mints (`block_cursor`, always with `beforeSeq`) and the bounds it stamps on a snapshot (`history_bounds_of`), over
//! input event logs and real temporary SQLite indexes. The unit tests (`history_test.rs`) pin the walk against pages written by hand; these pin that
//! the two sides agree.
use crate::common::*;
use crate::mcp_host::{THREAD, host_api, open_turn, run_tool, sink, sink_event, tool_named, turn_ready, wire};
use orq_agent_host_1::agent_host::services::ThreadStore;
use orq_agent_host_2::agent_host::orchestration::testing::create_recording_logger;
use orq_agent_host_index_1::agent_host::index::{CatchUpInput, IndexedThreadMeta, ThreadIndex, ThreadIndexOptions, create_thread_index};
use orq_api_5::api_pkg::SessionSummary;
use orq_mcp_3::mcp::fixtures::chat_summary;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_3::mcp::transcript::TranscriptRange;
use orq_mcp_4::mcp::reads::read_thread;
use orq_mcp_tools_1::mcp::history::{HistoryUnavailable, HistoryUnavailableReason, read_older_history, unavailable_hint};
use orq_mcp_tools_3::mcp::tools::sessions::sessions_family;
use std::collections::{BTreeSet, HashSet};

const PROJECT: &str = "/work/project";

/// The daemon routes read_transcript reads: `…/history` is `read_history` with `before` passed through and `turns` clamped. It counts the history
/// reads.
struct HostApi {
    api: Rc<FakeDaemonApi>,
    history_reads: Rc<Cell<usize>>,
}
fn history_api(host: &TestHost) -> HostApi {
    let history_reads = Rc::new(Cell::new(0));
    let reads = history_reads.clone();
    let tab = SessionSummary { id: THREAD.into(), project_path: PROJECT.into(), cwd: PROJECT.into(), ..chat_summary() };
    let api = host_api(
        host,
        tab,
        Rc::new(move |host, path, query| {
            let reads = reads.clone();
            Box::pin(async move {
                if path != agent_chat_routes::history(THREAD) {
                    return Ok(None);
                }
                reads.set(reads.get() + 1);
                let turns = query.get("turns").map(|turns| rt::num::parse_int(turns, 10)).filter(|turns| turns.is_finite());
                let query = ThreadHistoryQuery {
                    before: query.get("before").filter(|before| !before.is_empty()).cloned(),
                    turns: Some(turns.map_or(THREAD_HISTORY_DEFAULT_TURNS, |turns| (turns as i64).clamp(1, THREAD_HISTORY_MAX_TURNS))),
                    ..Default::default()
                };
                Ok(Some(wire(200, &host.orchestrator.read_history(THREAD, query).await?)))
            })
        }),
    );
    HostApi { api, history_reads }
}

/// Turn `n`, seeded as a real thread gets it (§5.1): its opening; `rows` activity rows, one stamp apart; the reply; the turn settled.
async fn seed_turn(host: &TestHost, n: usize, rows: usize) {
    let turn_id = format!("turn-{n}");
    host.clock.advance(1_000);
    open_turn(host, &format!("ask-{n}"), &format!("ask {n}"), &turn_id).await;
    let mut activities = vec![];
    for i in 0..rows {
        host.clock.advance(1);
        let id = format!("{turn_id}-row-{i}");
        let row = json!({ "id": id, "tone": "info", "activityKind": "runtime.warning", "summary": format!("row {i} of turn {n}"), "turnId": turn_id });
        activities.push(activity_event(&id, THREAD, &host.clock.now_iso(), row));
    }
    if !activities.is_empty() {
        sink(host, activities).await;
    }
    host.clock.advance(1);
    let reply = json!({ "messageId": format!("reply-{n}"), "role": "assistant", "text": format!("reply {n}"), "streaming": false, "turnId": turn_id });
    sink(host, vec![sink_event(host, &format!("reply-{n}:sent"), "thread.message-sent", reply)]).await;
    sink(host, vec![turn_ready(host, &turn_id)]).await;
}

fn fresh_index() -> (Rc<dyn ThreadIndex>, TempDir) {
    let dir = temp_dir("mcp-history-index-");
    let index = create_thread_index(ThreadIndexOptions { file_path: dir.join("index.sqlite"), logger: create_recording_logger(), clock: None });
    assert!(index.available());
    (index, dir)
}

/// A real index of the event log seeded through the host sink.
struct Seeded {
    host: TestHost,
    index: Rc<dyn ThreadIndex>,
    api: HostApi,
    _dir: TempDir,
}
async fn thread_of(rows_per_turn: &[usize]) -> Seeded {
    let (index, dir) = fresh_index();
    let host = create_test_host(TestHostOptions { index: Some(index.clone()), ..Default::default() });
    host.create_thread(Default::default()).await.unwrap();
    for (i, rows) in rows_per_turn.iter().enumerate() {
        seed_turn(&host, i + 1, *rows).await;
    }
    host.settle().await.unwrap();
    index.drain().await;
    let api = history_api(&host);
    Seeded { host, index, api, _dir: dir }
}

/// Every row the log appended for turns `from`..`to`: its activities and its messages, the prompt included.
fn log_rows_of(host: &TestHost, from: i64, to: i64) -> Vec<String> {
    let in_range = |id: Option<&str>, prefix: &str| {
        id.and_then(|id| id.strip_prefix(prefix)?.parse::<i64>().ok()).is_some_and(|n| n >= from && n <= to)
    };
    let mut rows = vec![];
    for event in log(host, THREAD) {
        if let Some(event) = event.as_activity_appended() {
            let activity = &event.payload.activity;
            if in_range(activity.turn_id.as_deref(), "turn-") {
                rows.push(activity.id.to_string());
            }
        } else if let Some(event) = event.as_message_sent() {
            let id = event.payload.message_id.as_str();
            if if id.starts_with("ask-") { in_range(Some(id), "ask-") } else { in_range(event.payload.turn_id.as_deref(), "turn-") } {
                rows.push(id.to_owned());
            }
        }
    }
    rows
}
fn held(snap: &ThreadSnapshotPayload) -> HashSet<String> {
    snap.items.iter().map(|item| item.id().to_owned()).collect()
}
/// The ids `snap` is missing of the log's rows of turns `from`..`to`: none when the range was read whole.
fn missing_of(host: &TestHost, snap: &ThreadSnapshotPayload, from: i64, to: i64) -> Vec<String> {
    let held = held(snap);
    log_rows_of(host, from, to).into_iter().filter(|id| !held.contains(id)).collect()
}

/// One walk: the snapshot read fresh, then `read_older_history` over `[start, end]`, with the history reads it made.
struct Walked {
    snap: ThreadSnapshotPayload,
    snapshot: ThreadSnapshotPayload,
    unavailable: Option<HistoryUnavailable>,
    pages: usize,
}
async fn walk(api: &HostApi, start: i64, end: i64) -> Walked {
    let snap = read_thread(&*api.api, THREAD).await.unwrap();
    let before = api.history_reads.get();
    let read = read_older_history(&*api.api, THREAD, &snap, TranscriptRange { start, end }, Default::default()).await;
    let (snapshot, unavailable) = (read.snapshot.into_owned(), read.unavailable);
    Walked { snap, snapshot, unavailable, pages: api.history_reads.get() - before }
}
fn unread(from: i64, to: i64, reason: HistoryUnavailableReason) -> Option<HistoryUnavailable> {
    Some(HistoryUnavailable { turns: (from, to), reason })
}

/// read_transcript's older history against the real orchestrator (design 2026-09-23, C) > paging back by olderTurns through the tool never skips a turn, however much each read sheds
#[rt::test]
async fn paging_back_by_older_turns_through_the_tool_never_skips_a_turn_however_much_each_read_sheds() {
    let seeded = thread_of(&[60; 20]).await;
    let read = tool_named(&sessions_family(), "read_transcript");
    let mut shown = BTreeSet::new();
    let mut before_turn: Option<i64> = None;
    let mut shed = 0;
    for call in 0..40 {
        // Five turns asked, about two fit: the shed drops the oldest rows of every read.
        let mut args = json!({ "sessionId": THREAD, "turns": 5, "include": ["tools", "activity"], "maxChars": 15_000 });
        if let Some(before_turn) = before_turn {
            args["beforeTurn"] = json!(before_turn);
        }
        let r = run_tool(&read, args, seeded.api.api.clone()).await;
        assert_eq!(r.get("unavailableTurns"), None, "call {call}: every turn asked was read");
        let (from, to) = (r["coveredTurns"][0].as_i64().unwrap(), r["coveredTurns"][1].as_i64().unwrap());
        shown.extend(from..=to);
        if r.get("truncated").is_some_and(rt::json::truthy) {
            shed += 1;
        }
        let older = r["olderTurns"].as_i64().unwrap();
        assert_eq!(older, from - 1, "call {call}: counted back from the first turn shown");
        assert!(before_turn.is_none_or(|before_turn| older < before_turn - 1), "call {call}: always moves back");
        if older == 0 {
            break;
        }
        before_turn = Some(older + 1);
    }
    assert!(shed > 0, "pagination exercised truncated responses");
    assert!(shown.into_iter().eq(1..=20), "every turn was shown");
    seeded.host.stop().await.unwrap();
    seeded.index.stop().await;
}

/// read_transcript's older history against the real orchestrator (design 2026-09-23, C) > a turn larger than five pages: its latest rows are returned, and the hint names the call for the turns before it
#[rt::test]
async fn a_turn_larger_than_five_pages_its_latest_rows_are_returned_and_the_hint_names_the_call_for_the_turns_before_it() {
    // Turn 3 alone is 2 600 rows, entirely below the window; turn 5's evicted part is 2 500 rows below the window's start.
    let Seeded { host, index, api, _dir } = thread_of(&[10, 10, 2_600, 10, 3_000]).await;
    let snap = read_thread(&*api.api, THREAD).await.unwrap();
    assert_eq!(snap.history.unwrap().oldest_retained_ordinal, Some(5), "the window starts inside turn 5");

    let large = walk(&api, 3, 3).await;
    assert_eq!(large.pages, 5);
    assert_eq!(large.unavailable, unread(3, 3, HistoryUnavailableReason::Limit));
    // Five blocks of 400: exactly its latest 2 000 rows.
    let turn3: Vec<_> = log_rows_of(&host, 3, 3).into_iter().filter(|id| id.contains("-row-")).collect();
    let kept = held(&large.snapshot);
    assert_eq!(turn3.iter().filter(|id| kept.contains(*id)).collect::<Vec<_>>(), turn3[turn3.len() - 2_000..].iter().collect::<Vec<_>>());

    let wider = walk(&api, 1, 3).await;
    assert_eq!(wider.unavailable, unread(1, 3, HistoryUnavailableReason::Limit));
    let hint = unavailable_hint(&wider.unavailable.unwrap(), 3);
    assert!(hint.contains("beforeTurn: 3, turns: 2"), "{hint}");
    // The call the hint names reads turns 1 and 2 whole, in one page.
    let rest = walk(&api, 1, 2).await;
    assert_eq!((rest.pages, rest.unavailable, missing_of(&host, &rest.snapshot, 1, 2)), (1, None, vec![]));

    // The turn just before the window's oldest one is read from that turn's start: walking down from the window's boundary would spend all five
    // pages inside turn 5's evicted rows and never reach turn 4.
    let before = walk(&api, 4, 4).await;
    assert_eq!((before.pages, before.unavailable, missing_of(&host, &before.snapshot, 4, 4)), (1, None, vec![]));
    host.stop().await.unwrap();
    index.stop().await;
}

/// read_transcript's older history against the real orchestrator (design 2026-09-23, C) > restarted onto a fresh index: the turns the window no longer holds are named until the catch-up, then read whole
#[rt::test]
async fn restarted_onto_a_fresh_index_the_turns_the_window_no_longer_holds_are_named_until_the_catch_up_then_read_whole() {
    let first = thread_of(&[60; 20]).await;
    // Where the window begins, as a caught-up index says.
    let oldest = read_thread(&*first.api.api, THREAD).await.unwrap().history.unwrap().oldest_retained_ordinal.unwrap();
    first.host.stop().await.unwrap();
    // The next host starts on an empty index (as after the schema bump that rebuilds every index) and has not caught this thread up yet.
    let (index, _dir) = fresh_index();
    let host = create_test_host(TestHostOptions { store: Some(first.host.store.clone()), index: Some(index.clone()), ..Default::default() });
    let api = history_api(&host);
    let snap = read_thread(&*api.api, THREAD).await.unwrap();
    let bounds = json!({ "indexed": true, "hasOlder": false, "beforeCursor": null, "oldestRetainedOrdinal": null, "totalTurns": 0 });
    assert_eq!(to_value(&snap.history), bounds);
    let turn_count = started_turns(&snap.turns).len() as i64;

    let early = walk(&api, 2, 4).await;
    assert_eq!(early.pages, 0, "nothing to page yet");
    assert_eq!(early.unavailable, unread(2, 4, HistoryUnavailableReason::Unavailable));
    assert!(!missing_of(&host, &early.snapshot, 2, 4).is_empty(), "those turns really are partial");
    // A range reaching the window's oldest turn names the turns up to it; one after it is the window's alone.
    let reaching = walk(&api, oldest - 1, oldest + 1).await;
    assert_eq!(reaching.unavailable, unread(oldest - 1, oldest, HistoryUnavailableReason::Unavailable));
    assert_eq!(walk(&api, oldest + 1, turn_count).await.unavailable, None);

    let store = host.store.clone();
    let log_seq = store.last_seq(THREAD).await.unwrap();
    index
        .catch_up(CatchUpInput {
            meta: IndexedThreadMeta { thread_id: THREAD.into(), project_path: PROJECT.into(), title: "Test thread".into() },
            log_seq,
            read: Rc::new(move |cursor| Box::pin(store.read_events_from(THREAD, cursor))),
        })
        .await;
    let caught_up = walk(&api, 2, 4).await;
    let history = caught_up.snap.history.as_ref().unwrap();
    assert!(history.has_older);
    assert_eq!(history.oldest_retained_ordinal, Some(oldest));
    assert_eq!((caught_up.pages, caught_up.unavailable, missing_of(&host, &caught_up.snapshot, 2, 4)), (1, None, vec![]));
    host.stop().await.unwrap();
    index.stop().await;
    first.index.stop().await;
}
