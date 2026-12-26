//! Port of packages/api/src/agent-chat/agent-rows.test.ts: what a snapshot leaves out, the frame that brings it back, and its
//! replacement.
use super::*;
use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::RuntimeTaskStatus;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadMessageRole, ThreadSessionStatus};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::{DomainEvent, DomainEventBody, ThreadMessageSentPayload};
use orq_api_agent_chat_9::api_pkg::agent_chat::fold::{apply_domain_event, fold_thread, items_dropped_by_retention, to_thread_snapshot};
use rt::json::stringify;
use serde_json::{Value, json};
use test_helpers::{activity_with_id, agent_task, appended, created, ev, reset, session_set};

/// The api package's shared builders, as the fold's own tests have them.
#[path = "../../../../orq-api-agent-chat-9/src/api_pkg/agent_chat/test_helpers.rs"]
mod test_helpers;

/// `activity(kind, payload, { id, agentId, turnId })`.
fn owned(kind: &str, payload: Value, id: &str, agent_id: Option<&str>, turn_id: Option<&str>) -> ThreadActivityItem {
    ThreadActivityItem {
        agent_id: agent_id.map(Into::into),
        turn_id: turn_id.map(Into::into),
        ..activity_with_id(kind, payload, id)
    }
}

/// One activity's event, the row stamped when its event was (as ingestion stamps it: arrival order).
fn row(item: ThreadActivityItem) -> DomainEvent {
    let mut event = appended(item);
    let at = event.occurred_at.clone();
    let DomainEventBody::ThreadActivityAppended(payload) = &mut event.body else { unreachable!() };
    let activity = Rc::make_mut(&mut payload.activity);
    activity.created_at.clone_from(&at);
    activity.updated_at = at;
    event
}

/// [`row`] of a row of the turn `t1`.
fn t1(kind: &str, payload: Value, id: &str, agent_id: Option<&str>) -> DomainEvent {
    row(owned(kind, payload, id, agent_id, Some("t1")))
}

fn words(message_id: &str, text: &str, agent_id: Option<&str>, streaming: bool) -> DomainEvent {
    ev(ThreadMessageSentPayload {
        streaming,
        turn_id: Some("t1".into()),
        agent_id: agent_id.map(Into::into),
        ..ThreadMessageSentPayload::new(message_id, ThreadMessageRole::Assistant, text)
    })
}

/// One agent's own call: start, output, completion, owned by `agent_id`.
fn call(agent_id: &str, call_id: &str) -> [DomainEvent; 3] {
    let owner = Some(agent_id);
    [
        t1("tool.started", json!({ "toolUseId": call_id, "title": "Bash" }), &format!("{call_id}-start"), owner),
        t1("tool.output", json!({ "toolUseId": call_id, "delta": "out" }), &format!("{call_id}-out"), owner),
        t1("tool.completed", json!({ "toolUseId": call_id, "title": "Bash" }), &format!("{call_id}-done"), owner),
    ]
}

/// A fleet: a settled agent `done` (calls, words, a nested agent's launch it owns, an older log's unstamped chunk), a running
/// agent `live`, a background shell `sh`, an interrupted agent `cut` with a call a pending approval names, and the parent's own
/// rows between them all.
fn fleet() -> Vec<DomainEvent> {
    let (done, cut) = (Some("done"), Some("cut"));
    let mut events = vec![
        created(),
        session_set(ThreadSessionStatus::Running, Some("t1")),
        words("p1", "Starting the fleet", None, false),
        t1(
            "task.started",
            agent_task("done", json!({ "title": "Done", "prompt": "do it", "toolUseId": "launch-done" })),
            "done-launch",
            None,
        ),
        t1("task.started", agent_task("live", json!({ "title": "Live" })), "live-launch", None),
        t1("task.started", json!({ "taskId": "sh", "agentKind": "background", "title": "npm test" }), "sh-launch", None),
        t1("task.started", agent_task("cut", json!({ "title": "Cut" })), "cut-launch", None),
    ];
    events.extend(call("done", "d1"));
    events.push(words("dw1", "Looking at the code", done, false));
    events.push(t1("tool.output", json!({ "toolUseId": "sh-1", "delta": "PASS" }), "sh-out", Some("sh")));
    events.extend(call("live", "l1"));
    events.extend([
        t1("task.progress", agent_task("done", json!({ "summary": "reading", "lastToolName": "Read" })), "done-progress", done),
        t1("tool.progress", json!({ "toolUseId": "d2", "taskId": "done", "toolName": "Read" }), "d2-progress", done),
    ]);
    events.extend(call("done", "d2"));
    events.extend([
        // An older host's chunk of `done`'s call with no owner of its own.
        t1("tool.output", json!({ "toolUseId": "d2", "delta": "late" }), "d2-unstamped", None),
        t1("task.started", agent_task("nested", json!({ "title": "Nested", "parentAgentId": "done" })), "nested-launch", done),
        t1("tool.started", json!({ "toolUseId": "c1", "title": "Edit" }), "c1-start", cut),
        t1(
            "approval.requested",
            json!({ "requestId": "r1", "requestType": "file_change_approval", "toolUseId": "c1" }),
            "r1-req",
            cut,
        ),
    ]);
    events.extend(call("cut", "c2"));
    events.extend([
        words("p2", "Waiting on the agents", None, false),
        words("dw2", "All done", done, false),
        t1("task.completed", agent_task("done", json!({ "status": "completed", "summary": "done" })), "done-end", None),
        t1("task.completed", agent_task("nested", json!({ "status": "completed" })), "nested-end", done),
        t1("task.completed", agent_task("cut", json!({ "status": "stopped" })), "cut-end", None),
        words("lw1", "Still working", Some("live"), true),
    ]);
    events
}

fn ids(items: &[ThreadItem]) -> Vec<&str> {
    items.iter().map(ThreadItem::id).collect()
}

fn full_snapshot(events: &[DomainEvent]) -> (ThreadFoldState, ThreadSnapshotPayload) {
    let fold = fold_thread(events);
    let snapshot = to_thread_snapshot(&fold).unwrap();
    (fold, snapshot)
}

/// The client fold a snapshot frame rebuilds (the reducer's own inverse, enough for these tests).
fn client_fold(items: &[ThreadItem], events: &[DomainEvent]) -> ThreadFoldState {
    ThreadFoldState {
        items: Rc::new(items.to_vec()),
        activities: Rc::new(items.iter().filter_map(ThreadItem::as_activity).cloned().collect()),
        ..fold_thread(events)
    }
}

/// `agentRowsFrameOf` over the host's window, `items`, at the fold's own position.
fn frame_of(items: &[ThreadItem], fold: &ThreadFoldState, agent_ids: &[&str], max_bytes: Option<usize>) -> AgentRowsFrame {
    let agent_ids: Vec<String> = agent_ids.iter().map(|&id| id.into()).collect();
    agent_rows_frame_of(AgentRowsFrameInput { items, roster: &fold.roster, seq: fold.seq, agent_ids: &agent_ids, max_bytes })
}

fn position(order: &[&str], id: &str) -> usize {
    order.iter().position(|entry| *entry == id).unwrap_or_else(|| panic!("{id} is held"))
}

/// only a settled agent's own calls, words and their unstamped chunks are left out, and the agents are listed
#[test]
fn only_a_settled_agents_own_rows_are_left_out() {
    reset();
    let (_, snapshot) = full_snapshot(&fleet());
    let status = |id: &str| snapshot.roster.iter().find(|entry| entry.id == id).unwrap().status;
    assert_eq!(status("done"), RuntimeSubagentStatus::Completed);
    assert_eq!(status("live"), RuntimeSubagentStatus::Running);
    assert_eq!(status("cut"), RuntimeSubagentStatus::Interrupted);
    let omitted = omit_on_demand_agent_rows(snapshot.clone());
    assert_eq!(omitted.omitted_agent_ids, Some(vec!["cut".to_owned(), "done".to_owned()]));
    let held = ids(&omitted.items);
    let mut left: Vec<&str> = ids(&snapshot.items).into_iter().filter(|id| !held.contains(id)).collect();
    left.sort_unstable();
    assert_eq!(
        left,
        [
            "c2-done", "c2-out", "c2-start", "d1-done", "d1-out", "d1-start", "d2-done", "d2-out", "d2-start", "d2-unstamped", "dw1",
            "dw2"
        ]
    );
    // Kept: every launch and ending, the roster's progress rows, the request, the call the pending approval names, the live
    // agent's and the shell's rows.
    for id in [
        "done-launch", "done-end", "done-progress", "d2-progress", "nested-launch", "nested-end", "r1-req", "c1-start", "l1-start",
        "lw1", "sh-out", "cut-end",
    ] {
        assert!(held.contains(&id), "{id}");
    }
    // Nothing else of the snapshot moved.
    assert_eq!(omitted.roster, snapshot.roster);
    assert_eq!(omitted.pending, snapshot.pending);
    assert_eq!(omitted.seq, snapshot.seq);
}

/// a loop, a goal and a background shell are never on demand; idle and failed agents are
#[test]
fn a_loop_a_goal_and_a_shell_are_never_on_demand() {
    use RuntimeSubagentAgentKind::{Agent, Background};
    use RuntimeSubagentKind::{Goal, Loop, Subagent};
    use RuntimeTaskStatus::{Completed, Failed, Idle, Pending, Waiting};
    assert!(is_on_demand_agent(Agent, Subagent, Idle));
    assert!(is_on_demand_agent(Agent, Subagent, Failed));
    assert!(!is_on_demand_agent(Agent, Subagent, Waiting));
    assert!(!is_on_demand_agent(Agent, Subagent, Pending));
    assert!(!is_on_demand_agent(Background, Subagent, Completed));
    assert!(!is_on_demand_agent(Agent, Loop, Completed));
    assert!(!is_on_demand_agent(Agent, Goal, Completed));
}

/// an unstamped chunk is an agent's only while its call's owned rows are in the same list
#[test]
fn an_unstamped_chunk_follows_its_calls_owned_rows() {
    reset();
    let chunk: ThreadItem = activity_with_id("tool.output", json!({ "toolUseId": "x" }), "chunk").into();
    let start: ThreadItem = owned("tool.started", json!({ "toolUseId": "x" }), "start", Some("a"), None).into();
    let owner_in = |item: &ThreadItem, list: &[&ThreadItem]| {
        let list: Vec<ThreadItem> = list.iter().map(|&row| row.clone()).collect();
        on_demand_row_owner(item, &agent_call_owners_of(&list)).map(str::to_owned)
    };
    assert_eq!(owner_in(&chunk, &[&start, &chunk]).as_deref(), Some("a"));
    assert_eq!(owner_in(&chunk, &[&chunk]), None);
    // Stamped only in its payload: no drill-in shows it, nothing leaves it out.
    let payload_only: ThreadItem =
        activity_with_id("tool.output", json!({ "toolUseId": "x", "agentId": "a" }), "payload-only").into();
    assert_eq!(owner_in(&payload_only, &[&start, &payload_only]), None);
}

/// loading every omitted agent, one frame at a time, gives back the full window in the host's order
#[test]
fn loading_every_omitted_agent_gives_back_the_full_window() {
    reset();
    let events = fleet();
    let (fold, snapshot) = full_snapshot(&events);
    let omitted = omit_on_demand_agent_rows(snapshot.clone());
    let mut client = client_fold(&omitted.items, &events);
    for agent_id in omitted.omitted_agent_ids.iter().flatten() {
        let frame = frame_of(&snapshot.items, &fold, &[agent_id], None);
        assert_eq!(rt::json::to_value(&frame)["kind"], "agent-rows");
        assert_eq!(frame.seq, fold.seq);
        assert_eq!(frame.agent_ids, [agent_id.as_str()]);
        assert_eq!(frame.after.len(), frame.items.len());
        client = apply_agent_rows(client, &frame);
    }
    assert_eq!(ids(&client.items), ids(&snapshot.items));
    assert_eq!(*client.items, snapshot.items);
    assert_eq!(client.activities, fold.activities);
}

/// a frame places each row after the nearest row every client holds
#[test]
fn a_frame_places_each_row_after_the_nearest_row_every_client_holds() {
    reset();
    let mut events = fleet();
    let is_live_end =
        |event: &DomainEvent| matches!(&event.body, DomainEventBody::ThreadActivityAppended(payload) if payload.activity.id == "l1-done");
    let live_end = events.iter().position(is_live_end).unwrap();
    let mut between = words("dw-between", "A row after another agent's call", Some("done"), false);
    between.occurred_at = rt::date::iso(rt::date::parse(&events[live_end].occurred_at) as i64 + 1);
    events.insert(live_end + 1, between);
    for (event, seq) in events.iter_mut().zip(1..) {
        event.seq = seq;
    }
    let (fold, snapshot) = full_snapshot(&events);
    let frame = frame_of(&snapshot.items, &fold, &["done"], None);
    let placement: HashMap<&str, Option<&str>> =
        frame.items.iter().map(ThreadItem::id).zip(frame.after.iter().map(Option::as_deref)).collect();
    // After the launches (kept), never after another omittable agent's row.
    assert_eq!(placement["d1-start"], Some("cut-launch"));
    assert_eq!(placement["d1-out"], Some("cut-launch"));
    assert_eq!(placement["dw1"], Some("cut-launch"));
    // The shell's row is held by every client: a placement.
    assert_eq!(placement["d2-start"], Some("d2-progress"));
    assert_eq!(placement["d2-unstamped"], Some("d2-progress"));
    // So is a parent's message; the live agent's rows are never one (an omittable agent's).
    assert_eq!(placement["dw2"], Some("p2"));
    assert!(!placement.values().flatten().any(|anchor| anchor.starts_with("l1-")));
}

/// the replacement drops the rows the host no longer holds and takes a streamed message whole
#[test]
fn the_replacement_drops_evicted_rows_and_takes_a_streamed_message_whole() {
    reset();
    let mut events = vec![
        created(),
        session_set(ThreadSessionStatus::Running, Some("t1")),
        row(activity_with_id("task.started", agent_task("a", json!({})), "a-launch")),
    ];
    events.extend(call("a", "a1"));
    events.push(words("aw", "Hel", Some("a"), true));
    let (fold, snapshot) = full_snapshot(&events);
    // The client applied a delta of a message it did not hold: a partial message at the end.
    let not_the_agents: Vec<ThreadItem> = snapshot.items.iter().filter(|item| item.agent_id() != Some("a")).cloned().collect();
    let partial = apply_domain_event(client_fold(&not_the_agents, &events), &words("aw", "lo", Some("a"), true));
    let host_after = apply_domain_event(fold, &words("aw", "lo", Some("a"), true));
    assert_eq!(partial.items.iter().find(|item| item.id() == "aw").map(ThreadItem::kind), Some("message"));
    let frame = frame_of(&host_after.items, &host_after, &["a"], None);
    let loaded = apply_agent_rows(partial, &frame);
    let message = loaded.items.iter().find(|item| item.id() == "aw").and_then(ThreadItem::as_message);
    assert_eq!(message.map(|message| message.text.as_str()), Some("Hello"));
    assert_eq!(loaded.items.iter().filter(|item| item.id() == "aw").count(), 1, "one message, never two");
    assert_eq!(ids(&loaded.items), ids(&host_after.items));
    // A frame smaller than what the client holds: the rows it no longer names go.
    let last = frame.items.len() - 1;
    let smaller =
        AgentRowsFrame { items: frame.items[last..].to_vec(), after: frame.after[last..].to_vec(), ..frame.clone() };
    let smaller = apply_agent_rows(loaded, &smaller);
    assert!(!ids(&smaller.items).iter().any(|id| id.starts_with("a1")), "the host evicted them");
    assert!(ids(&smaller.items).contains(&"a-launch"), "a kept row is never touched");
}

/// a placement the client does not hold falls back to the agent's launch
#[test]
fn a_placement_not_held_falls_back_to_the_agents_launch() {
    reset();
    let events = fleet();
    let (fold, snapshot) = full_snapshot(&events);
    let omitted = omit_on_demand_agent_rows(snapshot.clone());
    // This client's own retention dropped the rows `done`'s first rows are placed after.
    let trimmed: Vec<ThreadItem> = omitted.items.iter().filter(|item| item.id() != "cut-launch").cloned().collect();
    let frame = frame_of(&snapshot.items, &fold, &["done"], None);
    let loaded = apply_agent_rows(client_fold(&trimmed, &events), &frame);
    let order = ids(&loaded.items);
    assert!(position(&order, "done-launch") < position(&order, "d1-start"), "after its launch");
    assert!(position(&order, "d1-start") < position(&order, "d1-out"), "in the host's order");
    assert!(position(&order, "d1-out") < position(&order, "dw1"));
    let of_the_frame = ids(&frame.items);
    let kept_order: Vec<&str> = order.into_iter().filter(|id| of_the_frame.contains(id)).collect();
    assert_eq!(kept_order, of_the_frame, "the agent's own rows keep the host's order");
}

/// the fold keeps folding and trimming after a replacement
#[test]
fn the_fold_keeps_folding_and_trimming_after_a_replacement() {
    reset();
    let events = fleet();
    let (fold, snapshot) = full_snapshot(&events);
    let omitted = omit_on_demand_agent_rows(snapshot.clone());
    let mut client =
        apply_agent_rows(client_fold(&omitted.items, &events), &frame_of(&snapshot.items, &fold, &["cut", "done"], None));
    let mut host = fold;
    // 500 parent rows past the window's gate, then 260 more rows of `done`: past its own window (200 + 50 slack), on both sides.
    for index in 0..500 {
        let event = row(activity_with_id("tool.completed", json!({ "toolUseId": format!("p{index}") }), &format!("p-{index}")));
        client = apply_domain_event(client, &event);
        host = apply_domain_event(host, &event);
    }
    for index in 0..260 {
        let payload = json!({ "toolUseId": "d9", "delta": index.to_string() });
        let event = row(owned("tool.output", payload, &format!("d9-{index}"), Some("done"), None));
        client = apply_domain_event(client, &event);
        host = apply_domain_event(host, &event);
    }
    assert_eq!(ids(&client.items), ids(&host.items));
    assert!(client.activities.iter().filter(|item| item.agent_id.as_deref() == Some("done")).count() <= 200 + 50);
    let trimmed = |state: &ThreadFoldState| state.evicted.is_some_and(|evicted| evicted.activities);
    assert!(trimmed(&host) && trimmed(&client), "both trimmed");
    assert_eq!(client.roster, host.roster);
    assert_eq!(client.pending, host.pending);
}

/// with the parent's rows left to load older, each of a relaunched agent's runs lands after its own launch
#[test]
fn each_run_of_a_relaunched_agent_lands_after_its_own_launch() {
    reset();
    let task = |kind: &str, extra: Value, id: &str, turn: &str| row(owned(kind, agent_task("a", extra), id, None, Some(turn)));
    let mut events = vec![
        created(),
        session_set(ThreadSessionStatus::Running, Some("t1")),
        task("task.started", json!({ "toolUseId": "first" }), "launch-1", "t1"),
        words("p1", "parent one", None, false),
    ];
    events.extend(call("a", "a1"));
    events.extend([
        task("task.completed", json!({ "status": "completed" }), "end-1", "t1"),
        words("p2", "parent two", None, false),
        task("task.started", json!({ "toolUseId": "second" }), "launch-2", "t2"),
        words("p3", "parent three", None, false),
    ]);
    events.extend(call("a", "a2"));
    events.push(task("task.completed", json!({ "status": "completed" }), "end-2", "t2"));
    let (fold, snapshot) = full_snapshot(&events);
    let omitted = omit_on_demand_agent_rows(snapshot.clone());
    // A bounded snapshot kept none of the parent's words the frame is placed after.
    let bounded: Vec<ThreadItem> = omitted.items.iter().filter(|item| item.as_message().is_none()).cloned().collect();
    let loaded = apply_agent_rows(client_fold(&bounded, &events), &frame_of(&snapshot.items, &fold, &["a"], None));
    assert_eq!(
        ids(&loaded.items),
        ["launch-1", "a1-start", "a1-out", "a1-done", "end-1", "launch-2", "a2-start", "a2-out", "a2-done", "end-2"]
    );
}

/// a frame past its byte cap keeps the newest rows that fit, counted in UTF-8, and says it is truncated
#[test]
fn a_frame_past_its_byte_cap_keeps_the_newest_rows_that_fit() {
    reset();
    let mut events = vec![
        created(),
        session_set(ThreadSessionStatus::Running, Some("t1")),
        t1("task.started", agent_task("a", json!({})), "a-launch", None),
    ];
    events.extend((0..4).map(|n| {
        let payload = json!({ "toolUseId": format!("c{n}"), "delta": "€".repeat(1_000) });
        t1("tool.output", payload, &format!("a-{n}"), Some("a"))
    }));
    let (fold, snapshot) = full_snapshot(&events);
    let capped = |max_bytes: Option<usize>| frame_of(&snapshot.items, &fold, &["a"], max_bytes);
    let whole = capped(None);
    let bytes = stringify(&whole).len();
    assert!(!whole.truncated);
    assert!(!stringify(&whole).contains("\"truncated\""));
    assert_eq!(capped(Some(bytes)), whole, "exactly at the cap: the same frame, whole");
    // "€" is three bytes: 7 000 bytes hold two of the four rows, not seven.
    let cut = capped(Some(7_000));
    assert!(cut.truncated);
    assert_eq!(ids(&cut.items), ["a-2", "a-3"]);
    assert_eq!(cut.after.len(), cut.items.len());
    assert!(stringify(&cut).len() <= 7_000);
    assert_eq!(capped(Some(10)).items, [], "nothing fits: no row, still truncated");
    assert!(capped(Some(10)).truncated);
}

/// Not a TS test: there the replacement is a new object, which no trimming step produced (`itemsDroppedByRetention` is keyed by
/// the state itself).
#[test]
fn a_replacement_reports_nothing_dropped_by_retention() {
    reset();
    let mut state = fold_thread([created()]);
    while items_dropped_by_retention(&state).is_empty() {
        state = apply_domain_event(state, &row(test_helpers::activity("tool.completed", json!({ "toolUseId": "p" }))));
    }
    let frame = AgentRowsFrame {
        seq: state.seq,
        agent_ids: vec!["a".into()],
        items: vec![owned("tool.output", json!({}), "a-0", Some("a"), None).into()],
        after: vec![None],
        truncated: false,
    };
    let loaded = apply_agent_rows(state, &frame);
    assert_eq!(loaded.items[0].id(), "a-0");
    assert!(items_dropped_by_retention(&loaded).is_empty());
}
