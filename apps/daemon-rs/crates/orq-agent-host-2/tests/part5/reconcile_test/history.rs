//! "Load older" over a real thread index, after the late rows of the reconcile's closings and of a rewind's kept turns.
use super::{closings_in, session, snapshot, sunk, sunk_row, thread};
use crate::kit::{cmd, log_of, sink};
use indexmap::IndexSet;
use orq_agent_host_2::agent_host::orchestration::testing::{FakeThreadStore, TestHost, TestHostOptions, create_recording_logger, create_test_host};
use orq_agent_host_index_1::agent_host::index::{ThreadIndex, ThreadIndexOptions, create_thread_index};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatCommandName, DomainEvent, MESSAGE_RETENTION_LIMIT, MESSAGE_RETENTION_SLACK, THREAD_HISTORY_DEFAULT_TURNS, ThreadHistoryPage,
    ThreadHistoryQuery, ThreadItem,
};
use rt::testing::{TempDir, temp_dir};
use serde_json::{Value, json};
use std::rc::Rc;

/// A real thread index in a temp dir: the message spans, late references and revert cuts are its own rules.
struct RealIndex {
    index: Rc<dyn ThreadIndex>,
    _dir: TempDir,
}
impl RealIndex {
    fn new() -> Self {
        let dir = temp_dir("orq-leftover-history-");
        let index = create_thread_index(ThreadIndexOptions { file_path: dir.join("index.sqlite"), logger: create_recording_logger(), clock: None });
        assert!(index.available());
        Self { index, _dir: dir }
    }
    fn host(&self, store: Option<&Rc<FakeThreadStore>>) -> TestHost {
        create_test_host(TestHostOptions { store: store.cloned(), index: Some(self.index.clone()), ..Default::default() })
    }
}
impl Drop for RealIndex {
    fn drop(&mut self) {
        self.index.close();
    }
}

/// One sink call per event, as a turn is fed: the pending-turn rule reads each on its own.
async fn sink_each(host: &TestHost, thread_id: &str, events: Vec<DomainEvent>) {
    for event in events {
        sink(host, thread_id, vec![event]).await;
    }
}

/// A `thread.message-sent`: `extra` is laid over it.
fn message(thread_id: &str, message_id: &str, role: &str, text: &str, extra: Value) -> DomainEvent {
    let mut payload = json!({ "messageId": message_id, "role": role, "text": text, "streaming": false, "turnId": null });
    rt::json::spread(payload.as_object_mut().unwrap(), &extra);
    sunk(thread_id, "thread.message-sent", payload)
}

async fn start_turn(host: &TestHost, thread_id: &str, turn_id: &str) {
    let prompt = format!("user:{turn_id}");
    let events = vec![
        message(thread_id, &prompt, "user", &format!("prompt for {turn_id}"), json!({})),
        sunk(thread_id, "thread.turn-start-requested", json!({ "turnId": null, "messageId": prompt, "interactionMode": "default" })),
        sunk(thread_id, "thread.session-set", session("running", Some(turn_id))),
    ];
    sink_each(host, thread_id, events).await;
}

async fn settle_turn(host: &TestHost, thread_id: &str) {
    sink(host, thread_id, vec![sunk(thread_id, "thread.session-set", session("ready", None))]).await;
}

/// `count` empty `runtime.warning` rows named `<label><i>`.
async fn warnings(host: &TestHost, thread_id: &str, label: &str, count: usize, over: Value) {
    let rows = (0..count).map(|i| sunk_row(thread_id, &format!("{label}{i}"), "runtime.warning", json!({}), over.clone())).collect();
    sink(host, thread_id, rows).await;
}

async fn parent_rows(host: &TestHost, thread_id: &str, turn_id: &str, count: usize) {
    warnings(host, thread_id, &format!("{turn_id}-row-"), count, json!({ "turnId": turn_id })).await;
}

async fn history_page(host: &TestHost, thread_id: &str, before: Option<String>, turns: Option<i64>) -> ThreadHistoryPage {
    host.orchestrator.read_history(thread_id, ThreadHistoryQuery { before, turns, window_cut: None }).await.unwrap()
}

/// Every page below `before`, each page's own cursor followed down.
async fn walk_history(host: &TestHost, thread_id: &str, before: Option<String>) -> Vec<ThreadHistoryPage> {
    let mut pages: Vec<ThreadHistoryPage> = vec![];
    let mut cursor = before;
    while cursor.is_some() {
        assert!(pages.len() < 50, "paging terminates");
        let page = history_page(host, thread_id, cursor, None).await;
        cursor = page.page.before_cursor.clone();
        pages.push(page);
    }
    pages
}

/// Every row id the log wrote: each activity's, each message's.
fn every_row_of(store: &FakeThreadStore, thread_id: &str) -> IndexSet<String> {
    let id_of = |event: &Rc<DomainEvent>| match (event.as_activity_appended(), event.as_message_sent()) {
        (Some(event), _) => Some(event.payload.activity.id.clone()),
        (_, Some(event)) => Some(event.payload.message_id.clone()),
        _ => None,
    };
    log_of(store, thread_id).iter().filter_map(id_of).collect()
}

fn ids_of(items: &[ThreadItem]) -> impl Iterator<Item = String> {
    items.iter().map(|item| item.id().to_owned())
}

fn holds(items: &[ThreadItem], id: &str) -> bool {
    items.iter().any(|item| item.id() == id)
}

/// No activity is on two pages.
fn assert_no_activity_twice(pages: &[ThreadHistoryPage]) {
    let mut seen = IndexSet::new();
    for item in pages.iter().flat_map(|page| &page.items).filter(|item| item.as_activity().is_some()) {
        assert!(seen.insert(item.id()), "no activity on two pages: {}", item.id());
    }
}

/// "Load older" loses no row: every activity and message the log ever wrote is in the window or on a page, and no activity is on two pages. (A row the window
/// keeps out of age order, the call's opening row, may be on a page too; readers dedupe by id.)
fn assert_nothing_lost(store: &FakeThreadStore, thread_id: &str, window: &[ThreadItem], pages: &[ThreadHistoryPage]) {
    assert_no_activity_twice(pages);
    let shown: IndexSet<String> = ids_of(window).chain(pages.iter().flat_map(|page| ids_of(&page.items))).collect();
    let lost: Vec<String> = every_row_of(store, thread_id).into_iter().filter(|id| !shown.contains(id)).collect();
    assert!(lost.is_empty(), "nothing is lost: {lost:?}");
}

/// The window a client reads once the index has taken every append, and the cursor of the history below it.
async fn read_window(host: &TestHost, index: &RealIndex, thread_id: &str) -> (Vec<ThreadItem>, Option<String>) {
    host.settle().await.unwrap();
    index.index.drain().await;
    let read = snapshot(host, thread_id).await;
    assert!(read.history.as_ref().is_some_and(|history| history.has_older), "the window has evicted: there is history to page");
    (read.items.clone(), read.history.as_ref().and_then(|history| history.before_cursor.clone()))
}

// reconcile: Load older after a first load closed an old turn's leftovers

/// A thread whose host died long after an OLD turn opened a call it never closed and a subagent's words it never settled: o-1 left both, then o-2 (`o2_rows`
/// parent rows) and o-3 filled the window past its limit. The fold keeps the open call's opening row whatever its age (`open_work`). Then the next host's
/// first load, and the "Load older" walk of the snapshot a client reads once the index has taken the closer.
async fn assert_history_loses_no_row_after_a_first_load_closer(o2_rows: usize) {
    let index = RealIndex::new();
    let first = index.host(None);
    let thread_id = thread(&first).await;
    start_turn(&first, &thread_id, "o-1").await;
    let call = |input: Value| {
        json!({
            "itemType": "command_execution", "toolUseId": "toolu_old", "status": "inProgress", "title": "Bash", "data": { "toolName": "Bash", "input": input }
        })
    };
    let over = json!({ "turnId": "o-1", "status": "inProgress" });
    let left_open = vec![
        sunk_row(&thread_id, "old-start", "tool.started", call(json!({})), over.clone()),
        sunk_row(&thread_id, "old-update", "tool.updated", call(json!({ "command": "npm run build" })), over),
        message(&thread_id, "assistant:agent-old:m1", "assistant", "Still looking", json!({ "streaming": true, "agentId": "agent-old" })),
    ];
    sink(&first, &thread_id, left_open).await;
    parent_rows(&first, &thread_id, "o-1", 40).await;
    settle_turn(&first, &thread_id).await;
    for (turn_id, count) in [("o-2", o2_rows), ("o-3", 300)] {
        plain_turn(&first, &thread_id, turn_id, count).await;
    }
    first.settle().await.unwrap();
    index.index.drain().await;
    first.stop().await.unwrap();
    let store = first.store.clone();
    let log_length = log_of(&store, &thread_id).len();

    let next = index.host(Some(&store));
    next.orchestrator.reconcile().await;
    snapshot(&next, &thread_id).await;
    let (window, before) = read_window(&next, &index, &thread_id).await;
    let appended = log_of(&store, &thread_id)[log_length..].to_vec();
    assert_eq!(closings_in(&appended), [["tool.completed", "toolu_old"]]);
    assert_eq!(appended.len(), 1, "the call's closer, and nothing for the message");

    let pages = walk_history(&next, &thread_id, before).await;
    assert!(!pages.is_empty());
    assert_nothing_lost(&store, &thread_id, &window, &pages);
    next.stop().await.unwrap();
}

/// "small-thread history loses no row after a first-load closer"
#[rt::test]
async fn small_thread_history_loses_no_row_after_a_first_load_closer() {
    assert_history_loses_no_row_after_a_first_load_closer(300).await;
}

/// "large-thread history loses no row after a first-load closer"
#[rt::test]
async fn large_thread_history_loses_no_row_after_a_first_load_closer() {
    assert_history_loses_no_row_after_a_first_load_closer(2_200).await;
}

// Load older after a rewind keeps a turn a late row stretched

/// A background agent `agent-<turn>` launched in `turn_id`, with a call it started there: a row its later rows stamp with the same turn, however late they land
/// (the Claude normaliser's `ToolInFlight.turnId`).
async fn launch_agent(host: &TestHost, thread_id: &str, turn_id: &str) {
    let agent = format!("agent-{turn_id}");
    let task = json!({
        "taskId": agent, "agentKind": "agent", "taskType": "local_agent", "title": "Explore the repo", "toolUseId": format!("toolu_launch:{turn_id}")
    });
    let rows = vec![
        sunk_row(thread_id, &format!("launch:{turn_id}"), "task.started", task, json!({ "turnId": turn_id })),
        agent_call(thread_id, turn_id, "call-start", "tool.started", "inProgress"),
    ];
    sink(host, thread_id, rows).await;
}

fn agent_call(thread_id: &str, turn_id: &str, label: &str, kind: &str, status: &str) -> DomainEvent {
    let agent = format!("agent-{turn_id}");
    let payload = json!({
        "itemType": "command_execution", "toolUseId": format!("toolu_bg:{turn_id}"), "status": status, "title": "Bash", "agentId": agent,
        "data": { "toolName": "Bash", "input": { "command": "npm run build" } }
    });
    sunk_row(thread_id, &format!("{label}:{turn_id}"), kind, payload, json!({ "turnId": turn_id, "agentId": agent, "status": status }))
}

/// That call's completion, landing while a later turn runs, stamped with the turn it started in.
async fn complete_agent_call(host: &TestHost, thread_id: &str, turn_id: &str) {
    sink(host, thread_id, vec![agent_call(thread_id, turn_id, "call-done", "tool.completed", "completed")]).await;
}

async fn rewind(host: &TestHost, thread_id: &str, target_turn_count: i64) {
    let body = json!({ "commandId": cmd(), "targetTurnCount": target_turn_count });
    host.orchestrator.command(thread_id, AgentChatCommandName::Revert, body).await.unwrap();
    host.settle().await.unwrap();
}

/// A turn of `count` parent rows, prompt to settle.
async fn plain_turn(host: &TestHost, thread_id: &str, turn_id: &str, count: usize) {
    start_turn(host, thread_id, turn_id).await;
    parent_rows(host, thread_id, turn_id, count).await;
    settle_turn(host, thread_id).await;
}

/// The rows a rewind removed: every activity on one of `turn_ids`, and the prompt that opened each (the fold drops a removed turn's prompt with it).
fn removed_rows(store: &FakeThreadStore, thread_id: &str, turn_ids: &[&str]) -> IndexSet<String> {
    let on_one = |turn_id: &Option<String>| turn_id.as_deref().is_some_and(|turn_id| turn_ids.contains(&turn_id));
    let mut removed = IndexSet::new();
    for event in log_of(store, thread_id) {
        if let Some(event) = event.as_activity_appended() {
            let activity = &event.payload.activity;
            if on_one(&activity.turn_id) {
                removed.insert(activity.id.clone());
            }
        } else if let Some(event) = event.as_message_sent() {
            let opened = turn_ids.iter().any(|id| event.payload.message_id == format!("user:{id}"));
            if on_one(&event.payload.turn_id) || opened {
                removed.insert(event.payload.message_id.clone());
            }
        }
    }
    removed
}

/// "Load older" after the rewinds that removed `removed_turn_ids`: none of their rows is on a page or in the window, and every other row the log wrote is on one of
/// them, no activity on two pages. `unserved` names the other rows a test expects neither to show.
fn assert_rewound_history(
    store: &FakeThreadStore,
    thread_id: &str,
    window: &[ThreadItem],
    pages: &[ThreadHistoryPage],
    removed_turn_ids: &[&str],
    unserved: &[String],
) {
    let removed = removed_rows(store, thread_id, removed_turn_ids);
    assert!(!removed.is_empty(), "the rewind removed rows");
    assert_no_activity_twice(pages);
    let paged: IndexSet<String> = pages.iter().flat_map(|page| ids_of(&page.items)).collect();
    let served: Vec<&String> = removed.intersection(&paged).collect();
    assert!(served.is_empty(), "no page serves a removed turn's row: {served:?}");
    let shown: IndexSet<String> = ids_of(window).chain(paged).collect();
    let served: Vec<&String> = removed.intersection(&shown).collect();
    assert!(served.is_empty(), "nor does the window: {served:?}");
    let missing: Vec<String> = every_row_of(store, thread_id).into_iter().filter(|id| !removed.contains(id) && !shown.contains(id)).collect();
    assert_eq!(missing, unserved, "and every kept turn's row is still served");
}

// A kept turn's late rows past the cut, once the window has evicted them

/// `count` rows of the agent `agent_id`, in `turn_id`: they fill its own window (200) and evict its oldest rows.
async fn agent_rows(host: &TestHost, thread_id: &str, agent_id: &str, turn_id: &str, count: usize) {
    warnings(host, thread_id, &format!("{agent_id}:{turn_id}-row-"), count, json!({ "turnId": turn_id, "agentId": agent_id })).await;
}

/// A turn-end capture.
fn capture(thread_id: &str, turn_id: Option<&str>, turn_count: i64, label: &str, files: Value) -> DomainEvent {
    let payload = json!({
        "turnCount": turn_count, "turnId": turn_id, "ref": format!("{label}/{turn_count}"), "status": "ready", "files": files, "assistantMessageId": null,
        "completedAt": super::SUNK_AT
    });
    sunk(thread_id, "thread.turn-diff-completed", payload)
}

fn shell_payload(turn_id: &str, status: &str) -> Value {
    json!({
        "itemType": "command_execution", "toolUseId": format!("bgshell:shell-{turn_id}"), "status": status, "title": "Background shell",
        "agentId": format!("shell-{turn_id}"), "data": { "toolName": "Bash", "input": { "command": "npm run dev" }, "background": true }
    })
}

/// A background shell `shell-<turn>` started in `turn_id`: its item's opening row, there.
async fn start_shell(host: &TestHost, thread_id: &str, turn_id: &str) {
    let over = json!({ "turnId": turn_id, "agentId": format!("shell-{turn_id}"), "status": "inProgress" });
    let row = sunk_row(thread_id, &format!("shell-start:{turn_id}"), "tool.started", shell_payload(turn_id, "inProgress"), over);
    sink(host, thread_id, vec![row]).await;
}

/// That shell's `lines` output rows and its completion, landing later, each stamped with the turn it started in.
async fn shell_output(host: &TestHost, thread_id: &str, turn_id: &str, lines: usize) {
    let shell = format!("shell-{turn_id}");
    let line = |i: usize| {
        let payload = json!({ "toolUseId": format!("bgshell:{shell}"), "streamKind": "command_output", "delta": format!("ready in {i} ms\n") });
        sunk_row(thread_id, &format!("shell-line:{turn_id}:{i}"), "tool.output", payload, json!({ "turnId": turn_id, "agentId": shell }))
    };
    let mut rows: Vec<DomainEvent> = (0..lines).map(line).collect();
    let over = json!({ "turnId": turn_id, "agentId": shell, "status": "completed" });
    rows.push(sunk_row(thread_id, &format!("shell-done:{turn_id}"), "tool.completed", shell_payload(turn_id, "completed"), over));
    sink(host, thread_id, rows).await;
}

/// The pages that hold row `id`, by their place.
fn pages_holding(pages: &[ThreadHistoryPage], id: &str) -> Vec<usize> {
    pages.iter().enumerate().filter(|(_, page)| holds(&page.items, id)).map(|(place, _)| place).collect()
}

fn lists_turn(page: &ThreadHistoryPage, turn_id: &str) -> bool {
    page.turns.iter().any(|turn| turn.turn_id == turn_id)
}

/// No page folds more activities than a lossless one.
fn assert_bounded(pages: &[ThreadHistoryPage]) {
    for page in pages {
        let activities = page.items.iter().filter(|item| item.as_activity().is_some()).count();
        assert!(activities <= 400, "a page of {activities} activities");
    }
}

/// Whether the host warned since its log had `from` lines.
fn warned_since(host: &TestHost, from: usize) -> bool {
    host.logger.entries.borrow()[from..].iter().any(|entry| entry.level == "warn")
}

/// "a rewind to r-1: once evicted, r-1's late completion and capture are on a page, no row of r-2"
#[rt::test]
async fn a_rewind_keeps_a_late_completion_and_capture_on_a_page() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    start_turn(&host, &thread_id, "r-1").await;
    launch_agent(&host, &thread_id, "r-1").await;
    parent_rows(&host, &thread_id, "r-1", 40).await;
    settle_turn(&host, &thread_id).await;
    start_turn(&host, &thread_id, "r-2").await;
    parent_rows(&host, &thread_id, "r-2", 100).await;
    complete_agent_call(&host, &thread_id, "r-1").await;
    // r-1's turn-end capture, landing after the next turn's prompt: a slow capture on a big tree.
    let files = json!([{ "path": "src/app.ts", "additions": 3, "deletions": 1 }]);
    sink(&host, &thread_id, vec![capture(&thread_id, Some("r-1"), 1, "turn", files)]).await;
    parent_rows(&host, &thread_id, "r-2", 100).await;
    settle_turn(&host, &thread_id).await;
    rewind(&host, &thread_id, 1).await;
    // The agent works on in r-3 and its own window evicts the call; the parent's evicts the rest of r-1.
    start_turn(&host, &thread_id, "r-3").await;
    agent_rows(&host, &thread_id, "agent-r-1", "r-3", 300).await;
    parent_rows(&host, &thread_id, "r-3", 600).await;
    settle_turn(&host, &thread_id).await;
    let (window, before) = read_window(&host, &index, &thread_id).await;
    assert!(!holds(&window, "call-done:r-1"), "the window evicted the completion");

    let pages = walk_history(&host, &thread_id, before).await;
    let holding = pages_holding(&pages, "call-done:r-1");
    assert_eq!(holding.len(), 1, "the completion is on exactly one page");
    assert!(lists_turn(&pages[holding[0]], "r-1"), "which lists the turn it belongs to");
    let captured: Vec<_> = pages.iter().flat_map(|page| page.checkpoints.iter().map(|checkpoint| checkpoint.turn_id.as_deref())).collect();
    assert_eq!(captured, [Some("r-1")], "r-1's late capture is on a page too");
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-2"], &[]);
    host.stop().await.unwrap();
}

/// "a rewind to r-1: once evicted, a first-load closer on r-1 is on a page"
#[rt::test]
async fn a_rewind_keeps_a_first_load_closer_on_a_page() {
    let index = RealIndex::new();
    let first = index.host(None);
    let thread_id = thread(&first).await;
    start_turn(&first, &thread_id, "r-1").await;
    let call = json!({
        "itemType": "command_execution", "toolUseId": "toolu_parent:r-1", "status": "inProgress", "title": "Bash",
        "data": { "toolName": "Bash", "input": { "command": "npm test" } }
    });
    let over = json!({ "turnId": "r-1", "status": "inProgress" });
    sink(&first, &thread_id, vec![sunk_row(&thread_id, "parent-call:r-1", "tool.started", call, over)]).await;
    parent_rows(&first, &thread_id, "r-1", 40).await;
    settle_turn(&first, &thread_id).await;
    plain_turn(&first, &thread_id, "r-2", 200).await;
    first.settle().await.unwrap();
    index.index.drain().await;
    first.stop().await.unwrap();

    // The next host's first load closes the parent's call on r-1, after every row of r-2.
    let next = index.host(Some(&first.store));
    let log_length = log_of(&first.store, &thread_id).len();
    next.orchestrator.reconcile().await;
    snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();
    index.index.drain().await;
    // Found by its call, not by its place: a first load may append more than the closings.
    let appended = log_of(&first.store, &thread_id)[log_length..].to_vec();
    let closes = |event: &Rc<DomainEvent>| {
        let row = crate::kit::activity_of(event)?;
        (row.activity_kind == "tool.completed" && row.payload["toolUseId"] == "toolu_parent:r-1").then(|| row.id.clone())
    };
    let closer_id = appended.iter().find_map(closes).expect("the first load closed the parent's call");

    rewind(&next, &thread_id, 1).await;
    plain_turn(&next, &thread_id, "r-3", 600).await;
    let (window, before) = read_window(&next, &index, &thread_id).await;
    assert!(!holds(&window, &closer_id), "the window evicted the closer");
    let pages = walk_history(&next, &thread_id, before).await;
    assert_eq!(pages_holding(&pages, &closer_id).len(), 1, "the closer is on exactly one page");
    assert_rewound_history(&first.store, &thread_id, &window, &pages, &["r-2"], &[]);
    next.stop().await.unwrap();
}

/// "several rewinds: each kept turn's late rows are on a page once evicted, a removed turn's never"
#[rt::test]
async fn several_rewinds_keep_each_kept_turns_late_rows() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    // r-1's agent call completes during r-2; a rewind to r-1 removes r-2 and the agent r-2 launched.
    start_turn(&host, &thread_id, "r-1").await;
    launch_agent(&host, &thread_id, "r-1").await;
    parent_rows(&host, &thread_id, "r-1", 40).await;
    settle_turn(&host, &thread_id).await;
    start_turn(&host, &thread_id, "r-2").await;
    launch_agent(&host, &thread_id, "r-2").await;
    parent_rows(&host, &thread_id, "r-2", 60).await;
    complete_agent_call(&host, &thread_id, "r-1").await;
    parent_rows(&host, &thread_id, "r-2", 60).await;
    settle_turn(&host, &thread_id).await;
    rewind(&host, &thread_id, 1).await;
    // r-3's call completes during r-4, and so does r-2's, a removed turn's; a rewind to two turns keeps r-1 and r-3.
    start_turn(&host, &thread_id, "r-3").await;
    launch_agent(&host, &thread_id, "r-3").await;
    parent_rows(&host, &thread_id, "r-3", 40).await;
    settle_turn(&host, &thread_id).await;
    start_turn(&host, &thread_id, "r-4").await;
    parent_rows(&host, &thread_id, "r-4", 60).await;
    complete_agent_call(&host, &thread_id, "r-3").await;
    complete_agent_call(&host, &thread_id, "r-2").await;
    parent_rows(&host, &thread_id, "r-4", 60).await;
    settle_turn(&host, &thread_id).await;
    rewind(&host, &thread_id, 2).await;
    // Both kept agents work on in r-5: their own windows evict their calls.
    start_turn(&host, &thread_id, "r-5").await;
    agent_rows(&host, &thread_id, "agent-r-1", "r-5", 300).await;
    agent_rows(&host, &thread_id, "agent-r-3", "r-5", 300).await;
    parent_rows(&host, &thread_id, "r-5", 600).await;
    settle_turn(&host, &thread_id).await;
    let (window, before) = read_window(&host, &index, &thread_id).await;
    let kept = ["call-done:r-1", "call-done:r-3"];
    for id in kept {
        assert!(!holds(&window, id), "the window evicted {id}");
    }

    let pages = walk_history(&host, &thread_id, before).await;
    for id in kept {
        assert_eq!(pages_holding(&pages, id).len(), 1, "{id} is on exactly one page");
    }
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-2", "r-4"], &[]);
    host.stop().await.unwrap();
}

/// r-1 starts a dev server, which prints `lines` lines during r-2, every one of them r-1's row; a rewind to r-1, then r-3 fills the window.
async fn shell_lines_in_a_cut(host: &TestHost, thread_id: &str, lines: usize) {
    start_turn(host, thread_id, "r-1").await;
    start_shell(host, thread_id, "r-1").await;
    parent_rows(host, thread_id, "r-1", 300).await;
    settle_turn(host, thread_id).await;
    start_turn(host, thread_id, "r-2").await;
    parent_rows(host, thread_id, "r-2", 50).await;
    shell_output(host, thread_id, "r-1", lines).await;
    parent_rows(host, thread_id, "r-2", 50).await;
    settle_turn(host, thread_id).await;
    rewind(host, thread_id, 1).await;
    plain_turn(host, thread_id, "r-3", 600).await;
}

/// "a kept turn's late rows count toward a page's activities: no page folds more than a lossless one"
#[rt::test]
async fn a_kept_turns_late_rows_count_toward_a_page() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    shell_lines_in_a_cut(&host, &thread_id, 300).await;
    let (window, before) = read_window(&host, &index, &thread_id).await;
    assert!(!holds(&window, "shell-line:r-1:0"), "the window evicted the shell's first lines");

    let pages = walk_history(&host, &thread_id, before).await;
    assert_bounded(&pages);
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-2"], &[]);
    host.stop().await.unwrap();
}

/// "a cut with more late rows than a page holds is served without them, as before, and says so"
#[rt::test]
async fn a_cut_with_too_many_late_rows_is_served_without_them() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    shell_lines_in_a_cut(&host, &thread_id, 600).await;
    let (window, before) = read_window(&host, &index, &thread_id).await;

    let warning_start = host.logger.entries.borrow().len();
    let pages = walk_history(&host, &thread_id, before).await;
    let is_late = |id: &str| id.starts_with("shell-line:r-1:") || id == "shell-done:r-1";
    let served: Vec<String> = pages.iter().flat_map(|page| ids_of(&page.items)).filter(|id| is_late(id)).collect();
    assert!(served.is_empty(), "no page serves the cut's late rows: {served:?}");
    assert_bounded(&pages);
    // What the window no longer holds of them is all that is missing.
    let unserved: Vec<String> = every_row_of(&host.store, &thread_id).into_iter().filter(|id| is_late(id) && !holds(&window, id)).collect();
    assert!(!unserved.is_empty(), "the window evicted some of them");
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-2"], &unserved);
    assert!(warned_since(&host, warning_start), "the host says a page went without them");
    host.stop().await.unwrap();
}

/// "a page lists a late row's turn only when it lists no later one: a rewind of it reaches the page either way"
#[rt::test]
async fn a_page_lists_a_late_rows_turn_only_when_it_lists_no_later_one() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    // A long second turn separates r-1's call from its completion during r-3. Rewinding to two turns keeps r-1 and r-2.
    start_turn(&host, &thread_id, "r-1").await;
    launch_agent(&host, &thread_id, "r-1").await;
    parent_rows(&host, &thread_id, "r-1", 40).await;
    settle_turn(&host, &thread_id).await;
    plain_turn(&host, &thread_id, "r-2", 2_200).await;
    start_turn(&host, &thread_id, "r-3").await;
    parent_rows(&host, &thread_id, "r-3", 50).await;
    complete_agent_call(&host, &thread_id, "r-1").await;
    settle_turn(&host, &thread_id).await;
    host.settle().await.unwrap();
    index.index.drain().await;
    rewind(&host, &thread_id, 2).await;
    start_turn(&host, &thread_id, "r-4").await;
    agent_rows(&host, &thread_id, "agent-r-1", "r-4", 300).await;
    parent_rows(&host, &thread_id, "r-4", 600).await;
    settle_turn(&host, &thread_id).await;
    let (window, before) = read_window(&host, &index, &thread_id).await;
    let pages = walk_history(&host, &thread_id, before).await;
    let holding = *pages_holding(&pages, "call-done:r-1").first().expect("the completion is on a page");
    assert!(lists_turn(&pages[holding], "r-2"), "which meets r-2, after r-1: a rewind that removes r-1 removes r-2 too");
    assert!(!lists_turn(&pages[holding], "r-1"), "so r-1 is left to the page that holds its own rows");
    assert!(pages.iter().enumerate().any(|(place, page)| place != holding && lists_turn(page, "r-1")));
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-3"], &[]);
    host.stop().await.unwrap();
}

/// "late rows written after the rewind retain their turn on bounded history pages"
#[rt::test]
async fn late_rows_after_the_rewind_retain_their_turn() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    start_turn(&host, &thread_id, "r-1").await;
    start_shell(&host, &thread_id, "r-1").await;
    parent_rows(&host, &thread_id, "r-1", 40).await;
    settle_turn(&host, &thread_id).await;
    plain_turn(&host, &thread_id, "r-2", 50).await;
    rewind(&host, &thread_id, 1).await;
    // The dev server r-1 started prints on after the rewind, before the next prompt: a thousand rows of r-1 that no turn's range holds, each one an activity
    // the index positions.
    shell_output(&host, &thread_id, "r-1", 1_000).await;
    plain_turn(&host, &thread_id, "r-3", 600).await;
    let (window, before) = read_window(&host, &index, &thread_id).await;
    let pages = walk_history(&host, &thread_id, before).await;
    let only_shell = |page: &&ThreadHistoryPage| !page.items.is_empty() && page.items.iter().all(|item| item.id().starts_with("shell-"));
    let shell_only: Vec<ThreadHistoryPage> = pages.iter().filter(only_shell).cloned().collect();
    assert!(!shell_only.is_empty(), "a page holds nothing but the shell's lines");
    for page in &shell_only {
        let listed: Vec<&str> = page.turns.iter().map(|turn| turn.turn_id.as_str()).collect();
        assert_eq!(listed, ["r-1"], "and lists their turn, which no range of it meets");
    }
    assert_bounded(&shell_only);
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-2"], &[]);
    host.stop().await.unwrap();
}

// Right after a rewind: nothing a revert hid from the per-class windows is out of reach

/// The snapshot a client reads once the index has taken every append, and every page "Load older" then reads, as the client asks (the store's
/// `loadHistoryPages`): first by the snapshot's cursor, or without one when the snapshot has none (`nextHistoryCursor`), then by each page's own; always with
/// the default `turns`.
async fn walk_as_the_client(host: &TestHost, index: &RealIndex, thread_id: &str) -> (Vec<ThreadItem>, Vec<ThreadHistoryPage>) {
    let (window, mut before) = read_window(host, index, thread_id).await;
    let mut pages: Vec<ThreadHistoryPage> = vec![];
    loop {
        assert!(pages.len() < 50, "paging terminates");
        let page = history_page(host, thread_id, before.filter(|before| !before.is_empty()), Some(THREAD_HISTORY_DEFAULT_TURNS)).await;
        before = page.page.before_cursor.clone();
        pages.push(page);
        if before.is_none() {
            return (window, pages);
        }
    }
}

/// `count` rows the agent `agent_id` writes between parent turns: no turn, however long it runs.
async fn turnless_agent_rows(host: &TestHost, thread_id: &str, agent_id: &str, label: &str, count: usize) {
    warnings(host, thread_id, &format!("{agent_id}:{label}-"), count, json!({ "turnId": null, "agentId": agent_id })).await;
}

/// r-1 with a dev server and `r1_rows` parent rows, r-2 with `r2_rows` of its own and the shell's 300 lines, then a rewind to r-1 and no new turn.
async fn assert_every_evicted_row_is_reachable_after_a_rewind(r1_rows: usize, r2_rows: usize) {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    start_turn(&host, &thread_id, "r-1").await;
    start_shell(&host, &thread_id, "r-1").await;
    parent_rows(&host, &thread_id, "r-1", r1_rows).await;
    settle_turn(&host, &thread_id).await;
    start_turn(&host, &thread_id, "r-2").await;
    parent_rows(&host, &thread_id, "r-2", r2_rows).await;
    shell_output(&host, &thread_id, "r-1", 300).await;
    settle_turn(&host, &thread_id).await;
    rewind(&host, &thread_id, 1).await;
    let (window, pages) = walk_as_the_client(&host, &index, &thread_id).await;
    for id in ["r-1-row-0", "shell-line:r-1:0"] {
        assert!(!holds(&window, id), "the window evicted {id}");
    }
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-2"], &[]);
    host.stop().await.unwrap();
}

/// "after a rewind that left the parent below its limit, every evicted row is reachable (setup A)"
///
/// No new turn: the shell's window lies wholly in the cut, and the parent's is below its limit.
#[rt::test]
async fn every_evicted_row_is_reachable_with_the_parent_below_its_limit() {
    assert_every_evicted_row_is_reachable_after_a_rewind(560, 30).await;
}

/// "after a rewind whose only full window lies in its cut, every evicted row is reachable (setup B)"
#[rt::test]
async fn every_evicted_row_is_reachable_with_the_full_window_in_the_cut() {
    assert_every_evicted_row_is_reachable_after_a_rewind(400, 200).await;
}

/// "after a rewind with no full window left, an old launch row does not strand r-1's evicted rows"
#[rt::test]
async fn an_old_launch_row_does_not_strand_evicted_rows() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    start_turn(&host, &thread_id, "r-1").await;
    launch_agent(&host, &thread_id, "r-1").await;
    parent_rows(&host, &thread_id, "r-1", 600).await;
    settle_turn(&host, &thread_id).await;
    plain_turn(&host, &thread_id, "r-2", 100).await;
    rewind(&host, &thread_id, 1).await;
    let (window, pages) = walk_as_the_client(&host, &index, &thread_id).await;
    assert!(holds(&window, "launch:r-1"), "the launch row outlives the rows after it");
    assert!(!holds(&window, "r-1-row-0"), "the window evicted r-1's first rows");
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-2"], &[]);
    host.stop().await.unwrap();
}

/// "an agent's turnless rows reach a page once evicted: in the cut, and before the next prompt"
#[rt::test]
async fn an_agents_turnless_rows_reach_a_page_once_evicted() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    start_turn(&host, &thread_id, "r-1").await;
    launch_agent(&host, &thread_id, "r-1").await;
    parent_rows(&host, &thread_id, "r-1", 40).await;
    // r-1 answers, so a revert's message fallback restores nothing (`retain_messages_after_revert`).
    let answer = message(&thread_id, "assistant:r-1", "assistant", "Started the agent.", json!({ "turnId": "r-1" }));
    sink(&host, &thread_id, vec![answer]).await;
    settle_turn(&host, &thread_id).await;
    plain_turn(&host, &thread_id, "r-2", 60).await;
    // Between r-2 and the rewind (in the cut) the agent works on with no turn, says something, and a legacy turnless capture lands twice: counted 1, which a
    // rewind to one turn keeps, and 2, which it drops.
    turnless_agent_rows(&host, &thread_id, "agent-r-1", "cut", 150).await;
    let words = |id: &str, text: &str| message(&thread_id, id, "assistant", text, json!({ "agentId": "agent-r-1" }));
    let in_the_cut = vec![
        words("agent-r-1:cut-words", "Still exploring."),
        capture(&thread_id, None, 1, "legacy", json!([])),
        capture(&thread_id, None, 2, "legacy", json!([])),
    ];
    sink(&host, &thread_id, in_the_cut).await;
    rewind(&host, &thread_id, 1).await;
    // After the rewind, before any prompt: more of the agent's turnless rows and words.
    turnless_agent_rows(&host, &thread_id, "agent-r-1", "after", 400).await;
    sink(&host, &thread_id, vec![words("agent-r-1:after-words", "Found it.")]).await;
    let (window, pages) = walk_as_the_client(&host, &index, &thread_id).await;
    for id in ["agent-r-1:cut-0", "agent-r-1:after-0"] {
        assert!(!holds(&window, id), "the agent's window evicted {id}");
    }
    // The revert dropped the words spoken in its cut; the fold keeps what came after it.
    assert!(!holds(&window, "agent-r-1:cut-words"));
    assert!(holds(&window, "agent-r-1:after-words"));
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-2"], &["agent-r-1:cut-words".to_owned()]);
    let checkpoints = pages.iter().flat_map(|page| &page.checkpoints).filter(|checkpoint| checkpoint.turn_id.is_none());
    let turnless: Vec<i64> = checkpoints.map(|checkpoint| checkpoint.checkpoint_turn_count).collect();
    assert_eq!(turnless, [1], "the capture the rewind kept, alone");
    host.stop().await.unwrap();
}

// A turn-less prompt is on a page exactly when the fold keeps it

/// A turn the provider started by itself (no prompt, no request) with `count` parent rows.
async fn provider_turn(host: &TestHost, thread_id: &str, turn_id: &str, count: usize) {
    sink(host, thread_id, vec![sunk(thread_id, "thread.session-set", session("running", Some(turn_id)))]).await;
    parent_rows(host, thread_id, turn_id, count).await;
    settle_turn(host, thread_id).await;
}

/// A user message no turn claims: an idle host `/goal`, a refused send.
async fn idle_note(host: &TestHost, thread_id: &str) {
    sink(host, thread_id, vec![message(thread_id, NOTE, "user", &format!("a note: {NOTE}"), json!({}))]).await;
}
const NOTE: &str = "user:note";

/// "a turn-less prompt the fold's fallback restores out of a rewind's cut is on a page"
#[rt::test]
async fn a_restored_turnless_prompt_is_on_a_page() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    // r-1 has no prompt of its own, so a rewind to it restores one turn-less prompt no turn claims.
    provider_turn(&host, &thread_id, "r-1", 560).await;
    plain_turn(&host, &thread_id, "r-2", 30).await;
    // In the cut: after r-2's first line, before the rewind.
    idle_note(&host, &thread_id).await;
    rewind(&host, &thread_id, 1).await;
    let (window, pages) = walk_as_the_client(&host, &index, &thread_id).await;
    assert_eq!(pages_holding(&pages, NOTE).len(), 1, "one page serves the prompt the fold kept");
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-2"], &[]);
    host.stop().await.unwrap();
}

/// "a turn-less prompt a rewind drops is on no page, even inside a kept turn's range"
#[rt::test]
async fn a_dropped_turnless_prompt_is_on_no_page() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    plain_turn(&host, &thread_id, "r-1", 560).await;
    // In r-1's range, before the cut: r-1 has its own prompt, so the fold's fallback restores nothing.
    idle_note(&host, &thread_id).await;
    plain_turn(&host, &thread_id, "r-2", 30).await;
    rewind(&host, &thread_id, 1).await;
    let (window, pages) = walk_as_the_client(&host, &index, &thread_id).await;
    assert!(pages_holding(&pages, NOTE).is_empty(), "no page serves the prompt the fold dropped");
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-2"], &[NOTE.to_owned()]);
    host.stop().await.unwrap();
}

/// "a turn-less prompt one rewind restores and a later one drops: on a page between them, then on none"
#[rt::test]
async fn a_turnless_prompt_restored_then_dropped() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    provider_turn(&host, &thread_id, "r-1", 560).await;
    plain_turn(&host, &thread_id, "r-2", 30).await;
    idle_note(&host, &thread_id).await;
    rewind(&host, &thread_id, 1).await;
    let (_, pages) = walk_as_the_client(&host, &index, &thread_id).await;
    assert_eq!(pages_holding(&pages, NOTE).len(), 1, "restored by the first rewind: on a page");

    // r-3 answers its prompt and a steer: two user messages of its own, so a rewind to two turns restores no turn-less one.
    start_turn(&host, &thread_id, "r-3").await;
    let steer = message(&thread_id, "user:steer", "user", "and the tests too", json!({ "turnId": "r-3" }));
    sink(&host, &thread_id, vec![steer]).await;
    parent_rows(&host, &thread_id, "r-3", 20).await;
    settle_turn(&host, &thread_id).await;
    plain_turn(&host, &thread_id, "r-4", 20).await;
    rewind(&host, &thread_id, 2).await;
    let (window, pages) = walk_as_the_client(&host, &index, &thread_id).await;
    assert!(pages_holding(&pages, NOTE).is_empty(), "then no page serves it");
    assert_rewound_history(&host.store, &thread_id, &window, &pages, &["r-2", "r-4"], &[NOTE.to_owned()]);
    host.stop().await.unwrap();
}

/// "a page whose fold would evict a message beside its gap messages is served without its gap rows, and says so"
#[rt::test]
async fn a_page_that_would_evict_a_message_is_served_without_its_gap_rows() {
    let index = RealIndex::new();
    let host = index.host(None);
    let thread_id = thread(&host).await;
    provider_turn(&host, &thread_id, "r-1", 560).await;
    // More answers than a fold retains (2 000 plus its slack of 200), after r-1's last activity: every one of them lies in the block the first page folds, beside
    // the cut.
    let answers = MESSAGE_RETENTION_LIMIT + MESSAGE_RETENTION_SLACK + 100;
    let answer = |i: usize| message(&thread_id, &format!("answer:r-1:{i}"), "assistant", &format!("answer {i}"), json!({ "turnId": "r-1" }));
    sink(&host, &thread_id, (0..answers).map(answer).collect()).await;
    plain_turn(&host, &thread_id, "r-2", 30).await;
    // In the cut, restored by the fallback: the block's one gap row, a message; no gap activity arms the activity guard.
    idle_note(&host, &thread_id).await;
    rewind(&host, &thread_id, 1).await;
    let warning_start = host.logger.entries.borrow().len();
    let (_, pages) = walk_as_the_client(&host, &index, &thread_id).await;
    assert!(!pages_holding(&pages, &format!("answer:r-1:{}", answers - 1)).is_empty(), "a page folds the answers");
    assert!(pages_holding(&pages, NOTE).is_empty(), "that page goes without its gap message");
    assert!(warned_since(&host, warning_start), "the host says a page went without them");
    host.stop().await.unwrap();
}
