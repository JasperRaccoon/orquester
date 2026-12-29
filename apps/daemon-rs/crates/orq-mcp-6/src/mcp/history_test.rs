//! Port of apps/daemon/src/mcp/history.test.ts (the walk itself is orq-mcp-tools-1's).
use indexmap::IndexSet;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    Checkpoint, CheckpointFile, CheckpointStatus, HistoryCursor, ThreadActivityItem, ThreadActivityTone, ThreadHistoryBounds, ThreadItem,
    ThreadMessageItem, ThreadMessageRole, ThreadSnapshotPayload, Turn, agent_chat_routes, decode_history_cursor, encode_history_cursor,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_3::mcp::transcript::TranscriptRange;
use orq_mcp_tools_1::mcp::history::{
    HistoryUnavailable, HistoryUnavailableReason, OlderHistory, ReadOlderHistoryOptions, read_older_history, unavailable_hint,
};
use rt::{Error, json};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

/// A thread of `n` started turns, each an opening message the host wrote with the idle session's null turn id (linked back by
/// `user_message_id`), a tool call and a reply: its turn records, and each turn's rows. Built in order, so the fixture's stamps rise with
/// the log.
struct Thread {
    turns: Vec<Turn>,
    rows: Vec<Vec<ThreadItem>>,
}

fn thread(n: i64) -> Thread {
    let (mut turns, mut rows) = (Vec::new(), Vec::new());
    for t in 1..=n {
        let id = format!("t{t}");
        let ask = ThreadMessageItem { turn_id: None, id: format!("ask-{t}"), ..fixtures::message(ThreadMessageRole::User, &format!("ask {t}")) };
        let payload = json!({ "itemType": "command_execution", "toolUseId": format!("call-{t}"), "title": "pnpm test", "status": "completed" });
        let call = fixtures::activity("tool.completed", payload);
        let call = ThreadActivityItem { turn_id: Some(id.clone()), id: format!("call-{t}"), tone: ThreadActivityTone::Tool, ..call };
        let reply = fixtures::message(ThreadMessageRole::Assistant, &format!("reply {t}"));
        let reply = ThreadMessageItem { turn_id: Some(id.clone()), id: format!("reply-{t}"), ..reply };
        turns.push(Turn {
            turn_id: Some(id),
            turn_count: Some(t),
            requested_at: ask.created_at.clone(),
            started_at: Some(ask.created_at.clone()),
            completed_at: Some(reply.created_at.clone()),
            user_message_id: Some(ask.id.clone()),
            ..fixtures::turn()
        });
        rows.push(vec![ask.into(), call.into(), reply.into()]);
    }
    Thread { turns, rows }
}

impl Thread {
    fn rows_of(&self, from: usize, to: usize) -> Vec<ThreadItem> {
        self.rows[from - 1..to].concat()
    }
    /// The bounds a current host stamps on a window that holds turns `oldest`..n.
    fn bounds(&self, oldest: i64) -> ThreadHistoryBounds {
        ThreadHistoryBounds {
            indexed: Some(true),
            has_older: true,
            before_cursor: Some("window".into()),
            oldest_retained_ordinal: Some(oldest),
            total_turns: self.turns.len() as i64,
            window_cut: None,
            origin: rt::Origin::new(),
        }
    }
    /// A snapshot holding `items`, with `history`.
    fn holding(&self, items: Vec<ThreadItem>, history: ThreadHistoryBounds) -> ThreadSnapshotPayload {
        ThreadSnapshotPayload { turns: self.turns.clone(), items, history: Some(history), ..fixtures::snapshot() }
    }
    /// A snapshot whose window holds turns `oldest`..n.
    fn windowed(&self, oldest: usize) -> ThreadSnapshotPayload {
        self.holding(self.rows_of(oldest, self.turns.len()), self.bounds(oldest as i64))
    }
    /// The cursor a host mints for a page that begins in turn `k`: inside it, at `before_seq`.
    fn cursor_at(&self, k: usize, before_seq: i64) -> Option<String> {
        Some(encode_history_cursor(&HistoryCursor {
            thread_id: "c1".into(),
            before_anchor_at: self.turns[k - 1].requested_at.clone(),
            before_turn_id: format!("t{k}"),
            before_seq: Some(before_seq),
        }))
    }
    /// A stamp `ms` after turn `n` was requested: after its opening message, before its tool call.
    fn in_turn(&self, n: usize, ms: i64) -> String {
        after(&self.turns[n - 1].requested_at, ms)
    }
}

/// `at` + `ms`.
fn after(at: &str, ms: i64) -> String {
    rt::date::iso(rt::date::parse(at) as i64 + ms)
}
fn created_at(item: &ThreadItem) -> String {
    json::to_value(item)["createdAt"].as_str().unwrap().into()
}
fn is_message(item: &ThreadItem) -> bool {
    matches!(item, ThreadItem::Message(_))
}
fn messages_of(items: Vec<ThreadItem>) -> Vec<ThreadItem> {
    items.into_iter().filter(is_message).collect()
}

fn answer(items: Value, before_cursor: Value) -> DaemonResponse {
    let body = json!({ "threadId": "c1", "turns": [], "items": items, "checkpoints": [], "page": { "beforeCursor": before_cursor }, "seq": 999 });
    DaemonResponse { status: 200, body }
}
fn page(items: &[ThreadItem], before_cursor: Option<String>) -> DaemonResponse {
    answer(json::to_value(items), json!(before_cursor))
}
fn refusal(status: i64, code: &str, message: &str) -> DaemonResponse {
    DaemonResponse { status, body: json!({ "error": { "code": code, "message": message } }) }
}
fn rebuilding() -> DaemonResponse {
    refusal(503, "INDEX_UNAVAILABLE", "rebuilding")
}

/// A host answering each history request with the next of `answers`, then 404.
fn host(answers: Vec<DaemonResponse>) -> Rc<FakeDaemonApi> {
    let n = Cell::new(0);
    FakeDaemonApi::new().on_fn(DaemonMethod::Get, &agent_chat_routes::history("c1"), move |_| {
        n.set(n.get() + 1);
        let none = DaemonResponse { status: 404, body: json!({ "code": "NOT_FOUND", "message": "no more pages" }) };
        Ok(answers.get(n.get() - 1).cloned().unwrap_or(none))
    })
}
fn history_calls(api: &FakeDaemonApi) -> usize {
    api.calls.borrow().iter().filter(|call| call.path == agent_chat_routes::history("c1")).count()
}

/// The bounds of a host whose index has not caught up with the thread yet.
const BEHIND: ThreadHistoryBounds =
    ThreadHistoryBounds { indexed: Some(true), has_older: false, before_cursor: None, oldest_retained_ordinal: None, total_turns: 0, window_cut: None, origin: rt::Origin::new() };
/// The bounds of a host with no usable index at all.
const UNINDEXED: ThreadHistoryBounds =
    ThreadHistoryBounds { indexed: Some(false), has_older: false, before_cursor: None, oldest_retained_ordinal: None, total_turns: 0, window_cut: None, origin: rt::Origin::new() };

/// `activity(kind, payload, { turnId: "t<n>", createdAt })`.
fn row(kind: &str, payload: Value, n: usize, at: String) -> ThreadActivityItem {
    ThreadActivityItem { turn_id: Some(format!("t{n}")), created_at: at, ..fixtures::activity(kind, payload) }
}
/// `item` stamped with its own subagent.
fn stamped(item: ThreadActivityItem, agent_id: &str) -> ThreadActivityItem {
    ThreadActivityItem { agent_id: Some(agent_id.into()), ..item }
}

/// A subagent's rows in turns `from`..`to` as the host SERVES them: each call a tool.started and a tool.completed, the tool.updated rows
/// between them already projected away, so a full, trimmed window holds far fewer than 200 rows here.
fn served_calls(t: &Thread, agent_id: &str, from: usize, to: usize) -> Vec<ThreadItem> {
    let mut rows = Vec::new();
    for n in from..=to {
        for (kind, status, ms) in [("tool.started", "inProgress", 10), ("tool.completed", "completed", 20)] {
            let payload = json!({ "itemType": "command_execution", "toolUseId": format!("{agent_id}-{n}"), "status": status });
            rows.push(stamped(row(kind, payload, n, t.in_turn(n, ms)), agent_id).into());
        }
    }
    rows
}

/// An agent's launch in turn `n`, an anchor, kept whatever its age: a parent row naming it in `taskId` (Claude), or one [`stamped`] with
/// its own id as well (Codex, OpenCode).
fn launch(t: &Thread, agent_id: &str, n: usize) -> ThreadActivityItem {
    row("task.started", json!({ "taskId": agent_id, "agentKind": "agent", "title": agent_id }), n, t.in_turn(n, 5))
}
/// An agent's end in turn `n`: an anchor as [`launch`] is.
fn end(t: &Thread, agent_id: &str, n: usize) -> ThreadActivityItem {
    row("task.completed", json!({ "taskId": agent_id, "agentKind": "agent", "status": "completed" }), n, t.in_turn(n, 30))
}

/// The opening row of a call still running in turn `n`, which the fold keeps whatever its age (`open_work_of`): a `tool.started` no row
/// has closed.
fn open_call(t: &Thread, tool_use_id: &str, n: usize) -> ThreadActivityItem {
    let payload = json!({ "itemType": "command_execution", "toolUseId": tool_use_id, "status": "inProgress", "title": "npm run build" });
    ThreadActivityItem { tone: ThreadActivityTone::Tool, ..row("tool.started", payload, n, t.in_turn(n, 6)) }
}
/// The opening row of a background task still running in turn `n`: a `task.started` with no `task.completed`.
fn open_shell(t: &Thread, task_id: &str, n: usize) -> ThreadActivityItem {
    row("task.started", json!({ "taskId": task_id, "agentKind": "background", "title": "npm run dev" }), n, t.in_turn(n, 5))
}
/// Streamed output of the call `tool_use_id` in turns `from`..`to`, one chunk a turn.
fn chunks(t: &Thread, tool_use_id: &str, from: usize, to: usize, agent_id: Option<&str>) -> Vec<ThreadItem> {
    let chunk = |n: usize| {
        let payload = json!({ "toolUseId": tool_use_id, "streamKind": "command_output", "delta": format!("turn {n}\n") });
        let row = row("tool.output", payload, n, t.in_turn(n, 15));
        ThreadActivityItem { tone: ThreadActivityTone::Tool, agent_id: agent_id.map(Into::into), ..row }.into()
    };
    (from..=to).map(chunk).collect()
}

fn ids_of(items: &[ThreadItem]) -> Vec<String> {
    items.iter().map(|item| json::to_value(item)["id"].as_str().unwrap().to_owned()).collect()
}
fn unavailable(from: i64, to: i64) -> Option<HistoryUnavailable> {
    Some(HistoryUnavailable { turns: (from, to), reason: HistoryUnavailableReason::Unavailable })
}
fn limit(from: i64, to: i64) -> Option<HistoryUnavailable> {
    Some(HistoryUnavailable { turns: (from, to), reason: HistoryUnavailableReason::Limit })
}

/// Turns `start`..`end` read as the parent view, or as `agent_id`'s drill-in.
async fn read<'a>(api: &FakeDaemonApi, snap: &'a ThreadSnapshotPayload, start: i64, end: i64, agent_id: Option<&str>) -> OlderHistory<'a> {
    read_older_history(api, "c1", snap, TranscriptRange { start, end }, ReadOlderHistoryOptions { agent_id }).await
}
/// [`read`]'s `unavailable`.
async fn left(api: &FakeDaemonApi, snap: &ThreadSnapshotPayload, start: i64, end: i64, agent_id: Option<&str>) -> Option<HistoryUnavailable> {
    read(api, snap, start, end, agent_id).await.unavailable
}
/// Nothing was read: `snap` itself, and no turn named.
#[track_caller]
fn assert_whole(read: OlderHistory<'_>, snap: &ThreadSnapshotPayload) {
    assert_eq!(read, OlderHistory { snapshot: Cow::Borrowed(snap), unavailable: None });
}

/// no page is read when the window already holds the range, when the host predates history, or when nothing is older
#[rt::test]
async fn no_page_is_read_when_none_is_needed() {
    let t = thread(10);
    let api = host(vec![]);
    // The window's oldest turn may be partial, so only a range starting after it is the window's alone.
    let covered = t.windowed(7);
    let whole = read(&api, &covered, 8, 10, None).await;
    assert_eq!(whole.snapshot.items, t.rows_of(7, 10));
    assert_eq!(whole.unavailable, None);
    let legacy = ThreadSnapshotPayload { history: None, ..t.windowed(8) }; // an older host
    assert_whole(read(&api, &legacy, 1, 10, None).await, &legacy);
    // An index that knows every turn of the thread says nothing is older: its word is taken.
    let nothing_older = t.holding(t.rows_of(8, 10), ThreadHistoryBounds { has_older: false, before_cursor: None, ..t.bounds(8) });
    assert_whole(read(&api, &nothing_older, 1, 10, None).await, &nothing_older);
    let none = thread(0);
    let no_turns = none.holding(vec![], none.bounds(1));
    assert_whole(read(&api, &no_turns, 1, 0, None).await, &no_turns); // an empty range reads nothing
    assert_eq!(history_calls(&api), 0);
}

/// a host repeating its history cursor is bounded to five pages and reports missing turns
#[rt::test]
async fn a_repeated_cursor_is_bounded_to_five_pages() {
    let t = thread(12);
    let stuck = host(vec![page(&[], t.cursor_at(9, 90)); 9]);
    let missing = left(&stuck, &t.windowed(11), 1, 3, None).await;
    assert_eq!(history_calls(&stuck), 5);
    assert_eq!(missing, limit(1, 3));
}

/// a page read that fails — 503 INDEX_UNAVAILABLE, another status, a throw, a body that is no page — is never an error: the window's
/// rows are served and the turns left are named
#[rt::test]
async fn a_failed_page_read_is_never_an_error() {
    let t = thread(10);
    let snap = t.windowed(8);
    let body = |body: Value| Some(DaemonResponse { status: 200, body });
    let failures = [
        ("503 INDEX_UNAVAILABLE", Some(refusal(503, "INDEX_UNAVAILABLE", "Older history is not available on this host right now."))),
        ("404 THREAD_NOT_FOUND", Some(refusal(404, "THREAD_NOT_FOUND", "gone"))),
        ("a thrown call", None),
        ("a body without items", body(json!({ "threadId": "c1", "page": { "beforeCursor": null } }))),
        ("a cursor that is not a string", body(json!({ "threadId": "c1", "items": [], "checkpoints": [], "page": { "beforeCursor": 7 } }))),
    ];
    for (what, answer) in failures {
        let api = FakeDaemonApi::new().on_fn(DaemonMethod::Get, &agent_chat_routes::history("c1"), move |_| {
            answer.clone().ok_or_else(|| Error::new("socket hang up at /var/lib/orquester/daemon/agent-host.sock"))
        });
        let read = read(&api, &snap, 6, 10, None).await;
        assert_eq!(read.snapshot.items, t.rows_of(8, 10), "{what}: the window alone");
        assert!(!format!("{read:?}").contains("agent-host.sock"));
        // The window's oldest turn (8) may be partial: turns 6 to 8 were not read whole.
        assert_eq!(read.unavailable, unavailable(6, 8), "{what}");
    }
    // A failure after pages were read keeps them: the turns they hold whole are not named.
    let api = host(vec![page(&t.rows_of(5, 7), t.cursor_at(5, 50)), rebuilding()]);
    let partial = read(&api, &snap, 2, 10, None).await;
    assert_eq!(partial.unavailable, unavailable(2, 5));
    assert_eq!(ids_of(&partial.snapshot.items), ids_of(&t.rows_of(5, 10)));
    // A cursor that names no turn this thread has started cannot be placed: the walk stops there.
    let unknown = encode_history_cursor(&HistoryCursor {
        thread_id: "c1".into(),
        before_anchor_at: t.turns[0].requested_at.clone(),
        before_turn_id: "t-unknown".into(),
        before_seq: Some(3),
    });
    let foreign = host(vec![page(&t.rows_of(5, 7), Some(unknown))]);
    assert_eq!(left(&foreign, &snap, 2, 10, None).await, unavailable(2, 8));
}

/// a page's rows without the fields the transcript reads are dropped, never read into a failed call; bounds that are not the host's read
/// nothing
#[rt::test]
async fn unreadable_rows_are_dropped() {
    let t = thread(10);
    let at = &t.turns[5].requested_at;
    let malformed = [
        Value::Null,
        json!("row"),
        json!({ "id": "no-stamp", "kind": "message", "role": "user", "text": "x" }),
        json!({ "id": "no-kind", "createdAt": at, "activityKind": "tool.started", "summary": "s" }),
        json!({ "kind": "activity", "id": "no-activity-kind", "summary": "s", "createdAt": at }),
        json!({ "kind": "message", "id": "no-text", "role": "assistant", "createdAt": at }),
    ];
    let mut items: Vec<Value> = t.rows_of(5, 7).iter().map(json::to_value).collect();
    items.extend(malformed);
    let body = json!({ "threadId": "c1", "turns": [], "items": items, "checkpoints": [null, { "turnId": "t5" }], "page": { "beforeCursor": null }, "seq": 1 });
    let api = host(vec![DaemonResponse { status: 200, body }]);
    let window = t.windowed(8);
    let whole = read(&api, &window, 5, 10, None).await;
    assert_eq!(ids_of(&whole.snapshot.items), ids_of(&t.rows_of(5, 10)), "the well-formed rows, in log order");
    assert_eq!((&whole.snapshot.checkpoints, whole.unavailable), (&vec![], None));

    for over in [json!({ "indexed": "yes" }), json!({ "hasOlder": 1 }), json!({ "oldestRetainedOrdinal": "8" })] {
        let quiet = host(vec![]);
        let mut bounds = json::to_value(&t.bounds(8));
        json::spread(bounds.as_object_mut().unwrap(), &over);
        let odd = t.holding(t.rows_of(8, 10), json::from_value(bounds).unwrap());
        assert_eq!(left(&quiet, &odd, 1, 10, None).await, None, "{over}");
        assert_eq!(history_calls(&quiet), 0, "{over}");
    }
}

/// a host without a usable index: the range's turns with no row in the window are named, and nothing is read
#[rt::test]
async fn without_an_index_the_turns_with_no_row_are_named() {
    let t = thread(10);
    let api = host(vec![]);
    let unindexed = async |parts: &[Vec<ThreadItem>]| left(&api, &t.holding(parts.concat(), UNINDEXED), 3, 10, None).await;
    assert_eq!(unindexed(&[t.rows_of(5, 10)]).await, unavailable(3, 4));
    assert_eq!(unindexed(&[t.rows_of(3, 5), t.rows_of(7, 10)]).await, unavailable(6, 6));
    // A span, first to last: turn 5 has rows, but it lies between two turns that have none.
    assert_eq!(unindexed(&[t.rows_of(5, 5), t.rows_of(7, 10)]).await, unavailable(3, 6));
    // One row is enough: turn 3 by its reply's turn id, turn 4 by its opening message alone (named by userMessageId).
    let thin = [t.rows_of(3, 3).split_off(2), t.rows_of(4, 4)[..1].to_vec(), t.rows_of(5, 10)];
    assert_eq!(unindexed(&thin).await, None, "every turn has a row");
    assert_eq!(history_calls(&api), 0);
}

/// an index that has not caught up with the thread — it knows fewer turns — cannot place the window: the turns up to the window's oldest
/// are named, and nothing is read
#[rt::test]
async fn an_index_that_is_behind_names_the_turns_up_to_the_window() {
    let t = thread(10);
    let api = host(vec![]);
    // The first host start after an index rebuild: the thread is not indexed at all yet.
    let fresh = t.holding(t.rows_of(8, 10), BEHIND);
    // With no ordinal from the host, the window's oldest activity row says where it begins: turn 8, maybe partial.
    assert_eq!(left(&api, &fresh, 2, 3, None).await, unavailable(2, 3), "a range below the window");
    assert_eq!(left(&api, &fresh, 6, 10, None).await, unavailable(6, 8), "up to the window's oldest turn");
    assert_eq!(left(&api, &fresh, 8, 8, None).await, unavailable(8, 8));
    assert_eq!(left(&api, &fresh, 9, 10, None).await, None, "after it, the window's alone");
    // Caught up part of the way: the host's own ordinal, when it has one.
    let partway = t.holding(t.rows_of(8, 10), ThreadHistoryBounds { oldest_retained_ordinal: Some(7), total_turns: 6, ..BEHIND });
    assert_eq!(left(&api, &partway, 1, 10, None).await, unavailable(1, 7));
    // A window with no activity row at all cannot say where it begins: nothing is named for it.
    let chat_only = t.holding(messages_of(t.rows_of(8, 10)), BEHIND);
    assert_eq!(left(&api, &chat_only, 1, 10, None).await, None);
    assert_eq!(history_calls(&api), 0);
}

/// where the window begins is its oldest activity row that retention would drop — not a row it keeps whatever its age — and a turnless
/// one is placed by its time
#[rt::test]
async fn the_window_begins_at_its_oldest_droppable_row() {
    let t = thread(10);
    let api = host(vec![]);
    let at = |n: usize, ms: i64| after(&created_at(&t.rows_of(n, n)[0]), ms);
    // Rows of turn 2 the fold keeps however old: an agent's launch and end, a compaction marker in either spelling (`context-compaction`,
    // or the legacy `thread.state.changed {state: "compacted"}` an older log recorded), an open async question, and a subagent's own row
    // (its own window). The parent's window begins in turn 8.
    let sub = json!({ "itemType": "command_execution", "toolUseId": "sub", "status": "completed" });
    let kept: Vec<ThreadItem> = vec![
        row("task.started", json!({ "taskId": "a1", "agentKind": "agent", "title": "Explore" }), 2, at(2, 1)).into(),
        row("context-compaction", json!({ "state": "compacted" }), 2, at(2, 2)).into(),
        row("thread.state.changed", json!({ "state": "compacted" }), 2, at(2, 3)).into(),
        row("user-input.requested", json!({ "requestId": "q1", "responseMode": "message", "questions": [] }), 2, at(2, 4)).into(),
        stamped(row("tool.completed", sub, 2, at(2, 5)), "a1").into(),
        row("task.completed", json!({ "taskId": "a1", "agentKind": "agent", "status": "completed" }), 2, at(2, 6)).into(),
    ];
    let named = async |parts: &[Vec<ThreadItem>], start: i64| left(&api, &t.holding(parts.concat(), BEHIND), start, 10, None).await;
    assert_eq!(named(&[kept.clone(), t.rows_of(8, 10)], 3).await, unavailable(3, 8));
    // The legacy kind in any other state is no marker: retention drops it, so it says where the window begins.
    let not_marker = row("thread.state.changed", json!({ "state": "compacting" }), 5, at(5, 1));
    assert_eq!(named(&[kept.clone(), vec![not_marker.into()], t.rows_of(8, 10)], 3).await, unavailable(3, 5));
    // Kept rows alone: the oldest activity row of any kind is all there is to go by.
    assert_eq!(named(&[kept, messages_of(t.rows_of(8, 10))], 1).await, unavailable(1, 2));
    // A turnless row (a failure before the provider named the turn) belongs to the last turn requested before it.
    let failed = row("provider.turn.start.failed", json!({ "detail": "x" }), 6, at(6, 1));
    let failed = ThreadActivityItem { turn_id: None, tone: ThreadActivityTone::Error, ..failed };
    assert_eq!(named(&[vec![failed.into()], t.rows_of(8, 10)], 1).await, unavailable(1, 6));
    assert_eq!(history_calls(&api), 0);
}

/// a drill-in while the index catches up is judged by the subagent's own oldest row left, from the turn it was launched in
#[rt::test]
async fn a_drill_in_is_judged_by_its_own_oldest_row() {
    let t = thread(10);
    let api = host(vec![]);
    let named = async |items: &[ThreadItem], start: i64, agent_id: Option<&str>| {
        left(&api, &t.holding(items.to_vec(), BEHIND), start, 10, agent_id).await
    };

    // The parent's window begins in turn 3. a1, launched in turn 2, kept its rows from turn 6 on: its older ones went.
    let window = [vec![launch(&t, "a1", 2).into()], t.rows_of(3, 10), served_calls(&t, "a1", 6, 10)].concat();
    assert_eq!(named(&window, 4, None).await, None, "the parent's rows are whole from turn 3");
    assert_eq!(named(&window, 4, Some("a1")).await, unavailable(4, 6), "a1's own rows begin in turn 6");
    assert_eq!(named(&window, 1, Some("a1")).await, unavailable(2, 6), "from its launch turn: before it, a1 has no rows at all");
    assert_eq!(named(&window, 7, Some("a1")).await, None, "after its oldest row, a1's rows are whole");
    // An anchor stamped with the agent's own id is kept whatever its age: it says nothing about where the rows begin.
    let anchored = [vec![stamped(launch(&t, "a3", 2), "a3").into()], t.rows_of(3, 10), served_calls(&t, "a3", 7, 10)].concat();
    assert_eq!(named(&anchored, 1, Some("a3")).await, unavailable(2, 7));
    // An agent with no row left that has not ended is bounded by the oldest row any agent kept (the cross-agent window dropped the rest).
    let launches = vec![launch(&t, "a4", 3).into(), launch(&t, "a5", 4).into()];
    let gone = [launches, t.rows_of(3, 10), served_calls(&t, "a5", 5, 10)].concat();
    assert_eq!(named(&gone, 1, Some("a4")).await, unavailable(3, 5));
    // A background task (a shell) launches with a task.started that is no anchor: it still starts the span, while the window holds it.
    let shell = [vec![open_shell(&t, "sh1", 6).into()], t.rows_of(3, 10), served_calls(&t, "sh1", 6, 10)].concat();
    assert_eq!(named(&shell, 1, Some("sh1")).await, unavailable(6, 6));
    // The host's own ordinal, when it has one, still wins.
    let placed = t.holding(window, ThreadHistoryBounds { oldest_retained_ordinal: Some(8), total_turns: 5, ..BEHIND });
    assert_eq!(left(&api, &placed, 4, 10, Some("a1")).await, unavailable(4, 8));
    assert_eq!(history_calls(&api), 0);
}

/// a drill-in on a host without a usable index names the subagent's own span, as while the index catches up: a parent's row is no row of
/// the subagent's
#[rt::test]
async fn a_drill_in_without_an_index_names_its_own_span() {
    let t = thread(10);
    let api = host(vec![]);
    // The parent's rows reach back to turn 3 (turn 2 holds a1's launch alone); a1, launched in turn 2, kept its rows from turn 6 on.
    let window = [vec![launch(&t, "a1", 2).into()], t.rows_of(3, 10), served_calls(&t, "a1", 6, 10)].concat();
    let window = t.holding(window, UNINDEXED);
    // Every turn from 4 on has the parent's rows. A drill-in read them as a1's presence too, named nothing, and served a1's turns 4 and 5
    // empty.
    assert_eq!(left(&api, &window, 4, 10, None).await, None, "the parent view: every turn has its rows");
    assert_eq!(left(&api, &window, 4, 10, Some("a1")).await, unavailable(4, 6), "a1's own rows begin in turn 6");
    // From its launch turn: turn 1, where no row is left at all, is none of a1's.
    assert_eq!(left(&api, &window, 1, 10, None).await, unavailable(1, 1), "the parent view: the turn with no row");
    assert_eq!(left(&api, &window, 1, 10, Some("a1")).await, unavailable(2, 6));
    assert_eq!(left(&api, &window, 7, 10, Some("a1")).await, None, "after its oldest row, a1's rows are whole");
    assert_eq!(history_calls(&api), 0);
}

/// an agent with no row left ends its span at its end when its last task row is Claude's end — an end not stamped with the agent's own
/// id — else at the oldest row any agent kept
#[rt::test]
async fn an_agent_with_no_row_left_ends_its_span_at_its_end() {
    let t = thread(10);
    let api = host(vec![]);
    // a5 kept its rows from turn 7 on: the oldest row any agent kept. a4, launched in turn 2, kept none.
    let others = [vec![launch(&t, "a5", 2).into()], t.rows_of(3, 10), served_calls(&t, "a5", 7, 10)].concat();
    let launched: ThreadItem = launch(&t, "a4", 2).into();
    let ended = |n: usize| -> ThreadItem { end(&t, "a4", n).into() };
    // Whether the index is catching up or missing, a drill-in's span is the same.
    for bounds in [BEHIND, UNINDEXED] {
        let named = async |a4: Vec<ThreadItem>| {
            let items = [vec![launched.clone()], a4, others.clone()].concat();
            left(&api, &t.holding(items, bounds.clone()), 1, 10, Some("a4")).await
        };
        let how = format!("indexed: {:?}", bounds.indexed);
        // Ended in turn 4, or in turn 9: its end bounds it, before the oldest row any agent kept or after it. A Claude subagent that
        // resumes launches again, so a later run would show as a later launch.
        assert_eq!(named(vec![ended(4)]).await, unavailable(2, 4), "{how}");
        assert_eq!(named(vec![ended(9)]).await, unavailable(2, 9), "{how}");
        // An end stamped with its own id (Codex, OpenCode, Grok) bounds nothing: a child those adapters resume after its end works on
        // under its id with no new launch, so the oldest row any agent kept bounds it.
        assert_eq!(named(vec![stamped(end(&t, "a4", 4), "a4").into()]).await, unavailable(2, 7), "{how}: a stamped end");
        // Relaunched after it ended (a resumed agent keeps its id), its last task row is a launch: it may have worked on since, so, like
        // an agent that never ended, it is bounded by the oldest row any agent kept.
        assert_eq!(named(vec![ended(4), launch(&t, "a4", 5).into()]).await, unavailable(2, 7), "{how}");
        assert_eq!(named(vec![]).await, unavailable(2, 7), "{how}");
        // With rows left, its oldest row left bounds it, whatever ended since: from turn 6, or from turn 8, after the oldest row any agent
        // kept and before its end.
        let from_6 = [served_calls(&t, "a4", 6, 8), vec![ended(9)]].concat();
        assert_eq!(named(from_6).await, unavailable(2, 6), "{how}: rows left from turn 6");
        let from_8 = [served_calls(&t, "a4", 8, 8), vec![ended(9)]].concat();
        assert_eq!(named(from_8).await, unavailable(2, 8), "{how}: rows left from turn 8");
        // A task launched inside a4 (stamped with a4's id, as Claude stamps the owner, but naming itself in `taskId`) is that task's row:
        // its end is not a4's.
        let inside = vec![stamped(launch(&t, "n1", 3), "a4").into(), stamped(end(&t, "n1", 4), "a4").into()];
        assert_eq!(named(inside).await, unavailable(2, 7), "{how}");
    }
    assert_eq!(history_calls(&api), 0);
}

/// the opening row of work still running says nothing about where the parent's window begins: the fold keeps it whatever its age
#[rt::test]
async fn open_work_does_not_place_the_parents_window() {
    let t = thread(10);
    let api = host(vec![]);
    // A command started in turn 2 and still streaming, and a background shell started there too: the fold keeps both opening rows while
    // the window's other rows begin in turn 8.
    let openings = vec![open_call(&t, "build", 2).into(), open_shell(&t, "sh1", 2).into()];
    let running = [openings, t.rows_of(8, 10), chunks(&t, "build", 8, 10, None)].concat();
    let missing = left(&api, &t.holding(running, BEHIND), 3, 10, None).await;
    assert_eq!(missing, unavailable(3, 8), "the window begins in turn 8, not at an opening kept from turn 2");
    assert_eq!(history_calls(&api), 0);
}

/// the opening row of work still running says nothing about where a drill-in's rows begin, nor where the rows every agent kept do
#[rt::test]
async fn open_work_does_not_place_a_drill_in() {
    let t = thread(10);
    let api = host(vec![]);
    // sh1, a background shell started in turn 2: its task row, its own call's opening row, and output it kept from turn 6 on. a1, launched
    // in turn 2, started a long command in turn 3 and kept its rows from turn 7 on. a4, launched in turn 2, kept nothing: the rows any
    // agent kept bound it, and an opening kept whatever its age is none of them.
    let openings = vec![
        open_shell(&t, "sh1", 2).into(),
        stamped(open_call(&t, "bgshell:sh1", 2), "sh1").into(),
        launch(&t, "a1", 2).into(),
        launch(&t, "a4", 2).into(),
        stamped(open_call(&t, "a1-build", 3), "a1").into(),
    ];
    let output = chunks(&t, "bgshell:sh1", 6, 10, Some("sh1"));
    let build = chunks(&t, "a1-build", 7, 10, Some("a1"));
    let items = [openings, t.rows_of(3, 10), output, served_calls(&t, "a1", 7, 10), build].concat();
    for bounds in [UNINDEXED, BEHIND] {
        let how = format!("indexed: {:?}", bounds.indexed);
        let snap = t.holding(items.clone(), bounds);
        let named = async |agent_id: &str| left(&api, &snap, 1, 10, Some(agent_id)).await;
        assert_eq!(named("sh1").await, unavailable(2, 6), "{how}: sh1's rows begin in turn 6, not at its opening in turn 2");
        assert_eq!(named("a1").await, unavailable(2, 7), "{how}: a1's rows begin in turn 7, not at its opening in turn 3");
        assert_eq!(named("a4").await, unavailable(2, 6), "{how}: the oldest row any agent kept is sh1's output in turn 6");
    }
    assert_eq!(history_calls(&api), 0);
}

/// The parent view, and a drill-in's.
const VIEWS: [Option<&str>; 2] = [None, Some("a1")];

/// an empty page with a null cursor at the window's boundary or at a host's cursor — what a host answers where it could not plan a block
/// or read one back whole — is a failed read in both views, never the thread's first turn reached
#[rt::test]
async fn an_empty_page_with_a_null_cursor_is_a_failed_read() {
    let t = thread(10);
    let snap = t.windowed(8);
    for view in VIEWS {
        // The first page: nothing was read, and the window's oldest turn (8) may be partial, as after any failed read.
        let empty = host(vec![page(&[], None)]);
        let first = read(&empty, &snap, 2, 9, view).await;
        assert_eq!(history_calls(&empty), 1, "{view:?}");
        assert_eq!(first.unavailable, unavailable(2, 8), "{view:?}");
        assert_eq!(first.snapshot.items, t.rows_of(8, 10), "{view:?}: the window alone");
        // A later page: the page read before it is kept, and the turn it ends inside (5) is still partial.
        let pages = host(vec![page(&t.rows_of(5, 7), t.cursor_at(5, 50)), page(&[], None)]);
        let later = read(&pages, &snap, 2, 9, view).await;
        assert_eq!(later.unavailable, unavailable(2, 5), "{view:?}");
        assert_eq!(ids_of(&later.snapshot.items), ids_of(&t.rows_of(5, 10)), "{view:?}: the rows read are served");
        // A page whose every row is dropped as unreadable brought nothing either.
        let unreadable = host(vec![answer(json!([null, { "id": "no-kind" }]), Value::Null)]);
        assert_eq!(left(&unreadable, &snap, 2, 9, view).await, unavailable(2, 8), "{view:?}");
    }
}

/// the first page below turn end + 1 — the one cursor the walk mints itself — may come back empty: with no activity below it, the
/// thread's start is reached, and the parent view names only the turns with no row at all
#[rt::test]
async fn the_first_page_below_a_minted_cursor_may_be_empty() {
    let t = thread(10);
    // Turns 1 to 3 were replayed from a resumed conversation: pure chat, an opening message and a reply each, which message retention
    // keeps. The window's activities begin in turn 8: the host has an activity below that boundary, but none below turn 4, so it plans no
    // block there and answers an empty page with no cursor.
    let chat = |from: usize, to: usize| messages_of(t.rows_of(from, to));
    let holding = |items: Vec<ThreadItem>| t.holding([items, t.rows_of(8, 10)].concat(), t.bounds(8));
    for view in VIEWS {
        let api = host(vec![page(&[], None)]);
        let snap = holding(chat(1, 3));
        let read = read(&api, &snap, 1, 3, view).await;
        assert_eq!(history_calls(&api), 1, "{view:?}");
        let before = api.calls.borrow()[0].query.as_ref().unwrap()["before"].clone();
        let minted = HistoryCursor {
            thread_id: "c1".into(),
            before_anchor_at: t.turns[3].requested_at.clone(),
            before_turn_id: "t4".into(),
            before_seq: None,
        };
        assert_eq!(decode_history_cursor(&before, "c1"), Some(minted), "{view:?}: turn 4's start, minted from its turn record");
        assert_eq!(read.unavailable, None, "{view:?}: every turn of the range has its rows");
        assert_eq!(read.snapshot.items, [chat(1, 3), t.rows_of(8, 10)].concat(), "{view:?}: retained rows survive");
    }
    // The parent view's net still names a turn with no row at all: turn 1's chat went too.
    let empty = || host(vec![page(&[], None)]);
    assert_eq!(left(&empty(), &holding(chat(2, 3)), 1, 3, None).await, unavailable(1, 1));
    // The same empty page at the window's boundary (no cursor minted, the range reaches turn 8) is a failed read: the host has an activity
    // below that boundary.
    assert_eq!(left(&empty(), &holding(chat(1, 3)), 1, 9, None).await, unavailable(1, 8));
    // And a LATER page of a walk that began at a minted cursor: its cursor was the host's, which has an activity below it.
    for view in VIEWS {
        let pages = host(vec![page(&t.rows_of(4, 5), t.cursor_at(4, 40)), page(&[], None)]);
        assert_eq!(left(&pages, &t.windowed(8), 2, 5, view).await, unavailable(2, 4), "{view:?}");
    }
}

/// a drill-in's failed read starts at the turn the subagent was launched in, as its span without an index does: it has no rows before it
#[rt::test]
async fn a_drill_ins_failed_read_starts_at_its_launch() {
    let t = thread(10);
    // a1 was launched in turn 5 and a2 in turn 9; the window holds their rows (as served) from turn 8 and 9 on.
    let items = [
        vec![launch(&t, "a1", 5).into()],
        t.rows_of(8, 10),
        vec![launch(&t, "a2", 9).into()],
        served_calls(&t, "a1", 8, 10),
        served_calls(&t, "a2", 9, 10),
    ];
    let snap = t.holding(items.concat(), t.bounds(8));
    for answer in [page(&[], None), rebuilding()] {
        let named = async |view: Option<&str>| left(&host(vec![answer.clone()]), &snap, 2, 9, view).await;
        let why = &answer.body;
        assert_eq!(named(None).await, unavailable(2, 8), "the parent view: {why}");
        assert_eq!(named(Some("a1")).await, unavailable(5, 8), "a1, from its launch: {why}");
        assert_eq!(named(Some("a2")).await, None, "a2, launched after every turn the read left: {why}");
    }
}

/// a drill-in's page-limit span starts at the turn the subagent was launched in too, and both forms of the limit's hint name the call
/// that reads just those turns
#[rt::test]
async fn a_drill_ins_page_limit_starts_at_its_launch() {
    let t = thread(12);
    // a1's launch, an anchor the window keeps whatever its age, in turn `n`.
    let launched_in = |n: usize| t.holding([vec![launch(&t, "a1", n).into()], t.rows_of(11, 12)].concat(), t.bounds(11));
    // Each page reaches one turn further back, inside it: after five, turn 6 is the oldest whole one.
    let back = || host([10, 9, 8, 7, 6].map(|k| page(&t.rows_of(k, k), t.cursor_at(k, k as i64 * 10))).to_vec());
    assert_eq!(left(&back(), &launched_in(4), 2, 12, None).await, limit(2, 6), "the parent view");
    assert_eq!(left(&back(), &launched_in(4), 2, 12, Some("a1")).await, limit(4, 6), "a1 has no rows before turn 4");
    let hint = unavailable_hint(&limit(4, 6).unwrap(), 12);
    assert!(hint.starts_with("Turns 4–6 ") && hint.ends_with(" Read them with beforeTurn: 7, turns: 3."), "{hint}");
    assert_eq!(left(&back(), &launched_in(7), 2, 12, Some("a1")).await, None, "launched after every turn the walk left");
    // The limit inside the range's last turn: turn 9 alone outlasts five pages.
    let inside = || host([90, 80, 70, 60, 50].map(|seq| page(&[], t.cursor_at(9, seq))).to_vec());
    assert_eq!(left(&inside(), &launched_in(8), 6, 9, Some("a1")).await, limit(8, 9));
    let hint = unavailable_hint(&limit(8, 9).unwrap(), 9);
    assert!(hint.starts_with("Turn 9 is larger ") && hint.ends_with(" Read turn 8 with beforeTurn: 9, turns: 1."), "{hint}");
    assert_eq!(left(&inside(), &launched_in(9), 6, 9, Some("a1")).await, limit(9, 9));
}

/// the parent view's net: after a walk, a turn of the range with no row in the merged snapshot is still named — beside a failed read's
/// turns, never past the page limit; a drill-in has none
#[rt::test]
async fn the_parent_views_net_names_a_turn_with_no_row() {
    let t = thread(10);
    let window = t.windowed(8);
    // A page that ends the walk on a null cursor (the log's start reached) yet holds rows of turns 5 to 7 only.
    let some = host(vec![page(&t.rows_of(5, 7), None)]);
    let some = read(&some, &window, 2, 9, None).await;
    assert_eq!(some.unavailable, unavailable(2, 4));
    assert_eq!(ids_of(&some.snapshot.items), ids_of(&t.rows_of(5, 10)), "the rows read are served");
    // It runs after a failed read too, so an empty page, now a failed read, still names every turn the net named when it was taken for the
    // thread's first turn: here turn 9 as well, above the window's oldest turn, where no page reads.
    let holed = t.holding([t.rows_of(8, 8), t.rows_of(10, 10)].concat(), t.bounds(8));
    for answer in [page(&[], None), rebuilding()] {
        assert_eq!(left(&host(vec![answer.clone()]), &holed, 2, 10, None).await, unavailable(2, 9), "{}", answer.body);
        assert_eq!(left(&host(vec![answer.clone()]), &holed, 2, 10, Some("a1")).await, unavailable(2, 8), "a drill-in: {}", answer.body);
    }
    // Past the page limit the walk's own sentence stands: it names the call that reads on.
    let limited = host([7, 6, 5, 4, 3].map(|k| page(&t.rows_of(k, k), t.cursor_at(k, k as i64 * 10))).to_vec());
    assert_eq!(left(&limited, &holed, 1, 10, None).await, limit(1, 3));
    // A subagent has no row in the turns it did not run in, so there "no row" says nothing: a1, launched in turn 5, is read whole from its
    // launch on.
    let a1 = [vec![launch(&t, "a1", 5).into()], served_calls(&t, "a1", 5, 7)].concat();
    let api = host(vec![page(&[t.rows_of(5, 7), a1.clone()].concat(), None)]);
    let drill = read(&api, &window, 2, 9, Some("a1")).await;
    assert_eq!(drill.unavailable, None);
    let served: IndexSet<String> = ids_of(&drill.snapshot.items).into_iter().collect();
    assert!(ids_of(&a1).iter().all(|id| served.contains(id)), "a1's rows are served");
}

/// repeated history rows keep the window values once, in time order, with current checkpoints
#[rt::test]
async fn repeated_rows_keep_the_window_values_once() {
    let ask = fixtures::message(ThreadMessageRole::User, "go");
    let tool = |kind: &str, status: &str| {
        let payload = json!({ "itemType": "command_execution", "toolUseId": "tu1", "status": status });
        ThreadActivityItem { tone: ThreadActivityTone::Tool, ..fixtures::activity(kind, payload) }
    };
    let started = tool("tool.started", "inProgress");
    let progress = fixtures::activity("task.progress", json!({ "taskId": "a", "detail": "early" }));
    let progress = ThreadActivityItem { id: "task-progress:a".into(), ..progress };
    let completed = tool("tool.completed", "completed");
    let reply = fixtures::message(ThreadMessageRole::Assistant, "done");
    // A row replaced in place carries a fresh stamp: the window's copy of the progress row is newer than the completion.
    let fresh = after(&completed.created_at, 500);
    let payload = json!({ "taskId": "a", "detail": "late" });
    let replaced = ThreadActivityItem { payload, created_at: fresh.clone(), updated_at: fresh, ..progress.clone() };
    let cp = |turn_id: Option<&str>, completed_at: &str, path: &str| Checkpoint {
        turn_id: turn_id.map(Into::into),
        checkpoint_turn_count: 1,
        checkpoint_ref: format!("refs/{path}"),
        status: CheckpointStatus::Ready,
        files: vec![CheckpointFile { path: path.into(), additions: 1, deletions: 0, origin: rt::Origin::new() }],
        assistant_message_id: None,
        completed_at: completed_at.into(),
        origin: rt::Origin::new(),
    };
    let t = thread(2);
    let items: Vec<ThreadItem> = vec![replaced.into(), completed.clone().into(), reply.clone().into()];
    let checkpoints = vec![cp(Some("t1"), &reply.created_at, "window.ts"), cp(None, &reply.created_at, "turnless.ts")];
    let snap = ThreadSnapshotPayload { checkpoints, ..t.holding(items.clone(), t.bounds(2)) };
    // Newest page first, as they are read; the two pages share the tool's start row.
    let page = |items: [ThreadItem; 2], checkpoints: Vec<Checkpoint>, before_cursor: Option<String>| {
        let page = json!({ "beforeCursor": before_cursor });
        let items = json::to_value(&items);
        let body = json!({ "threadId": "c1", "turns": [], "items": items, "checkpoints": json::to_value(&checkpoints), "page": page, "seq": 9 });
        DaemonResponse { status: 200, body }
    };
    let newest = vec![cp(Some("t1"), &ask.created_at, "page.ts"), cp(Some("t0"), &ask.created_at, "older.ts")];
    let oldest = vec![cp(None, &ask.created_at, "page-turnless.ts")];
    let api = host(vec![
        page([started.clone().into(), progress.clone().into()], newest, t.cursor_at(1, 3)),
        page([ask.clone().into(), started.clone().into()], oldest, None),
    ]);
    let merged = read(&api, &snap, 1, 2, None).await.snapshot;
    let order = [&ask.id, &started.id, &completed.id, &progress.id, &reply.id];
    let order: Vec<String> = order.into_iter().cloned().collect();
    assert_eq!(ids_of(&merged.items), order, "each row once, in log order: the progress row at its window copy's time");
    let row = json::to_value(&merged.items[3]);
    assert_eq!(row["payload"]["detail"], "late", "the window's copy of a row a page repeats");
    let paths: Vec<&str> = merged.checkpoints.iter().map(|checkpoint| checkpoint.files[0].path.as_str()).collect();
    assert_eq!(paths, ["older.ts", "window.ts", "turnless.ts"], "the window's checkpoint for t1 wins; a page's without a turn id is not kept");
    assert_eq!(snap.items, items, "the snapshot is not touched");
}
