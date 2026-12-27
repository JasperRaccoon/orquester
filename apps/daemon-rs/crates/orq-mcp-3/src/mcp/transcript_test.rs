//! Port of apps/daemon/src/mcp/transcript.test.ts
use super::{
    TranscriptEntry, TranscriptEntryKind as Kind, TranscriptFileChange, TranscriptInclude, TranscriptOptions, TranscriptResult, TranscriptTool,
    TranscriptUnavailable, transcript_entries,
};
use crate::mcp::fixtures::{WF, activity, head, message, roster_agent, snapshot, stamp, turn, workflow_roster};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AttachmentRef, Checkpoint, CheckpointFile, CheckpointStatus, GOAL_ACTIVITY_KIND, GOAL_COMMAND_FAILED_ACTIVITY_KIND,
    GOAL_STATUS_ACTIVITY_KIND, RuntimeSubagent, RuntimeSubagentAgentKind, RuntimeSubagentKind, RuntimeSubagentStatus as Status, TaskWorkflowPhase,
    ThreadActivityItem, ThreadActivityTone as Tone, ThreadHead, ThreadItem, ThreadMessageItem, ThreadMessageKind, ThreadMessageRole as Role,
    ThreadSnapshotPayload, Turn, TurnState, slim_activity_payload,
};
use orq_mcp_1::mcp::result::result_bytes;
use rt::{date, str16};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::rc::Rc;

const ALL: &[TranscriptInclude] = TranscriptInclude::ALL;
const TOOLS: &[TranscriptInclude] = &[TranscriptInclude::Tools];

/// `{ turns: 5, include: ALL, maxChars: 100_000 }`, the options most tests start from.
fn whole<'a>() -> TranscriptOptions<'a> {
    TranscriptOptions { turns: 5, include: ALL, max_chars: 100_000, ..Default::default() }
}
fn drill(agent_id: &str) -> TranscriptOptions<'_> {
    TranscriptOptions { agent_id: Some(agent_id), ..whole() }
}
fn within<'a>(max_chars: i64) -> TranscriptOptions<'a> {
    TranscriptOptions { max_chars, ..whole() }
}
fn including(include: &[TranscriptInclude]) -> TranscriptOptions<'_> {
    TranscriptOptions { include, ..whole() }
}

/// A result's size as `max_chars` counts it: the whole result's JSON, in UTF-8 bytes (what `ok()` caps).
fn budget_size(r: &TranscriptResult) -> i64 {
    result_bytes(r)
}

fn said<'a>(role: Role, text: &str, turn_id: impl Into<Option<&'a str>>) -> ThreadMessageItem {
    ThreadMessageItem { turn_id: turn_id.into().map(str::to_owned), ..message(role, text) }
}
fn user(text: &str, turn_id: &str) -> ThreadItem {
    said(Role::User, text, turn_id).into()
}
fn assistant(text: &str, turn_id: &str) -> ThreadItem {
    said(Role::Assistant, text, turn_id).into()
}
/// A message under an id of its own.
fn named<'a>(role: Role, text: &str, turn_id: impl Into<Option<&'a str>>, id: &str) -> ThreadItem {
    ThreadMessageItem { id: id.into(), ..said(role, text, turn_id) }.into()
}
fn row<'a>(kind: &str, payload: Value, turn_id: impl Into<Option<&'a str>>) -> ThreadActivityItem {
    ThreadActivityItem { turn_id: turn_id.into().map(str::to_owned), ..activity(kind, payload) }
}
fn labelled(kind: &str, payload: Value, tone: Tone, summary: &str) -> ThreadItem {
    ThreadActivityItem { tone, summary: summary.into(), ..row(kind, payload, "t1") }.into()
}
/// A row of tone `tool`.
fn tool<'a>(kind: &str, payload: Value, turn_id: impl Into<Option<&'a str>>) -> ThreadActivityItem {
    ThreadActivityItem { tone: Tone::Tool, ..row(kind, payload, turn_id) }
}
fn owned(agent_id: &str, item: ThreadActivityItem) -> ThreadActivityItem {
    ThreadActivityItem { agent_id: Some(agent_id.into()), ..item }
}
fn at(n: i64, item: ThreadActivityItem) -> ThreadActivityItem {
    ThreadActivityItem { created_at: stamp(n), updated_at: stamp(n), ..item }
}
fn id_of(item: &ThreadItem) -> Option<String> {
    Some(item.id().to_owned())
}

/// A started turn requested when `requested` was written; settled when `completed` was.
fn turn_of(id: &str, count: i64, requested: &ThreadItem, completed: &ThreadItem) -> Turn {
    let requested_at = requested.created_at().to_owned();
    Turn {
        turn_id: Some(id.into()),
        turn_count: Some(count),
        started_at: Some(requested_at.clone()),
        requested_at,
        completed_at: Some(completed.created_at().into()),
        ..turn()
    }
}
/// `turn({turnId, turnCount, requestedAt: stamp(n)})`.
fn turn_at(id: &str, count: i64, n: i64) -> Turn {
    Turn { turn_id: Some(id.into()), turn_count: Some(count), requested_at: stamp(n), ..turn() }
}

fn of_items(items: Vec<ThreadItem>) -> ThreadSnapshotPayload {
    ThreadSnapshotPayload { items, ..snapshot() }
}
fn with_roster(items: Vec<ThreadItem>, roster: Vec<Rc<RuntimeSubagent>>) -> ThreadSnapshotPayload {
    ThreadSnapshotPayload { roster, ..of_items(items) }
}

/// An instant just after the last item: where a checkpoint that closes the turn sorts.
fn after(items: &[ThreadItem]) -> String {
    date::iso(date::parse_ms(items.last().unwrap().created_at()).unwrap() + 500)
}
fn checkpoint(files: Vec<CheckpointFile>, completed_at: String) -> Checkpoint {
    Checkpoint {
        turn_id: Some("t1".into()),
        checkpoint_turn_count: 1,
        checkpoint_ref: "refs/t1".into(),
        status: CheckpointStatus::Ready,
        files,
        assistant_message_id: None,
        completed_at,
        origin: rt::Origin::new(),
    }
}
/// A roster row with the fields the transcript reads.
fn listed(id: &str, agent_kind: RuntimeSubagentAgentKind, title: &str, status: Status) -> Rc<RuntimeSubagent> {
    Rc::new(RuntimeSubagent { agent_kind, title: title.into(), status, ..roster_agent(id) })
}

fn kinds(r: &TranscriptResult) -> Vec<Kind> {
    r.entries.iter().map(|e| e.kind).collect()
}
fn texts(r: &TranscriptResult) -> Vec<(Kind, Option<&str>)> {
    r.entries.iter().map(|e| (e.kind, e.text.as_deref())).collect()
}
fn of_kind(r: &TranscriptResult, kind: Kind) -> Option<&TranscriptEntry> {
    r.entries.iter().find(|e| e.kind == kind)
}
fn ids(r: &TranscriptResult) -> Vec<&str> {
    r.subagents.iter().map(|s| s.id.as_str()).collect()
}
fn json_of<T: serde::Serialize>(value: &T) -> Value {
    rt::json::to_value(value)
}
/// `text` without its last character, which must be the cut mark.
fn head_of(text: &str) -> &str {
    text.strip_suffix('…').unwrap_or_else(|| panic!("not marked as cut: {text}"))
}

fn two_turns() -> ThreadSnapshotPayload {
    let items: Vec<ThreadItem> = vec![
        user("hello", "t1"),
        said(Role::Reasoning, "thinking…", "t1").into(),
        assistant("hi", "t1"),
        ThreadMessageItem { attachments: Some(vec![AttachmentRef::image("a1", "shot.png", "image/png", 10)]), ..said(Role::User, "edit it", "t2") }.into(),
        tool("tool.started", json!({ "itemType": "command_execution", "toolUseId": "tu1", "title": "Run pnpm check", "command": "pnpm check", "status": "inProgress" }), "t2").into(),
        tool("tool.updated", json!({ "itemType": "command_execution", "toolUseId": "tu1", "detail": "…" }), "t2").into(),
        tool("tool.completed", json!({ "itemType": "command_execution", "toolUseId": "tu1", "title": "Run pnpm check", "status": "completed", "detail": "ok\n", "changedFiles": ["src/a.ts"] }), "t2").into(),
        row("task.started", json!({ "taskId": "task-1", "title": "Explore", "status": "running" }), "t2").into(),
        ThreadMessageItem { agent_id: Some("task-1".into()), ..said(Role::Assistant, "sub says", "t2") }.into(),
        owned("task-1", tool("tool.started", json!({ "itemType": "command_execution", "toolUseId": "tu-sub", "title": "ls", "status": "inProgress" }), "t2")).into(),
        row("task.completed", json!({ "taskId": "task-1", "title": "Explore", "status": "completed" }), "t2").into(),
        ThreadActivityItem { tone: Tone::Approval, ..row("approval.requested", json!({ "requestId": "r1", "requestKind": "command", "detail": "rm x" }), "t2") }.into(),
        ThreadActivityItem { tone: Tone::Approval, ..row("approval.resolved", json!({ "requestId": "r1", "decision": "accept" }), "t2") }.into(),
        row("user-input.requested", json!({ "requestId": "q1", "questions": [{ "id": "a", "header": "A", "question": "Pick?", "options": [] }] }), "t2").into(),
        row("turn.proposed.completed", json!({ "planId": "p1", "planMarkdown": "# plan" }), "t2").into(),
        row("context-compaction", json!({ "state": "compacted", "beforeTokens": 100, "afterTokens": 10 }), "t2").into(),
        ThreadActivityItem { summary: "History not available".into(), ..row("runtime.warning", json!({ "detail": "careful" }), "t2") }.into(),
        ThreadActivityItem { tone: Tone::Error, summary: "Turn failed".into(), ..row("provider.turn.start.failed", json!({ "detail": "Attachment rejected" }), "t2") }.into(),
        assistant("done", "t2"),
    ];
    // The fixture stamps are a module-wide counter, so anchor the checkpoint to the error row's stamp: a stable sort then places
    // "changes" after it and before "done".
    let changes_at = items[items.len() - 2].created_at().to_owned();
    let files = vec![CheckpointFile { path: "src/a.ts".into(), additions: 3, deletions: 1, origin: rt::Origin::new() }];
    ThreadSnapshotPayload {
        turns: vec![turn(), turn_of("t2", 2, &items[3], items.last().unwrap())],
        checkpoints: vec![Checkpoint { turn_id: Some("t2".into()), checkpoint_turn_count: 2, ..checkpoint(files, changes_at) }],
        roster: vec![listed("task-1", RuntimeSubagentAgentKind::Agent, "Explore", Status::Completed)],
        ..of_items(items)
    }
}

/// "parent view: every kind, tools folded per toolUseId, subagent rows as anchors, ordered by time"
#[test]
fn parent_view_every_kind_folded_and_ordered() {
    let r = transcript_entries(&two_turns(), whole());
    assert_eq!((r.turn_count, r.covered_turns, r.truncated), (2, Some((1, 2)), false));
    use Kind::*;
    assert_eq!(kinds(&r), [User, Reasoning, Assistant, User, Tool, Subagent, Approval, Question, Plan, Compaction, Warning, Error, Changes, Assistant]);
    // A command's detail is the one the GUI's row shows: trimmed.
    assert_eq!(
        json_of(&of_kind(&r, Tool).unwrap().tool),
        json!({ "type": "command_execution", "title": "Run pnpm check", "status": "completed", "command": "pnpm check", "detail": "ok", "changedFiles": ["src/a.ts"] })
    );
    assert_eq!(json_of(&of_kind(&r, Subagent).unwrap().subagent), json!({ "id": "task-1", "title": "Explore", "status": "completed" }));
    let approval = of_kind(&r, Approval).unwrap();
    assert_eq!((approval.request_id.as_deref(), approval.decision.as_deref(), approval.request_kind.as_deref()), (Some("r1"), Some("accept"), Some("command")));
    let question = of_kind(&r, Question).unwrap();
    assert_eq!((question.questions.clone(), question.answered), (Some(vec!["Pick?".into()]), Some(false)));
    assert_eq!(json_of(&of_kind(&r, Changes).unwrap().files), json!([{ "path": "src/a.ts", "additions": 3, "deletions": 1 }]));
    let prompt = r.entries.iter().find(|e| e.kind == User && e.turn == Some(2)).unwrap();
    assert_eq!(json_of(&prompt.attachments), json!([{ "name": "shot.png", "type": "image" }]));
    assert_eq!(of_kind(&r, Error).unwrap().text.as_deref(), Some("Turn failed: Attachment rejected"));
    assert!(!r.entries.iter().any(|e| e.agent_id.is_some()), "subagent-owned rows stay out of the parent view");
    assert_eq!(json_of(&r.subagents), json!([{ "id": "task-1", "title": "Explore", "status": "completed" }]));
}

/// Not in the TS suite: a tool's optional keys are listed in the order its rows first gave them, and a cut keeps that order.
#[test]
fn a_tools_keys_keep_the_order_its_rows_gave_them() {
    let patch = |kind: &str, over: Value| {
        let mut payload = json!({ "itemType": "file_change", "toolUseId": "p", "title": "Edit" });
        rt::json::spread(payload.as_object_mut().unwrap(), &over);
        ThreadItem::from(tool(kind, payload, "t1"))
    };
    let items = vec![
        patch("tool.started", json!({ "status": "inProgress", "changedFiles": ["a.ts"] })),
        patch("tool.updated", json!({ "detail": "patched" })),
        patch("tool.completed", json!({ "status": "completed", "command": "apply", "detail": "d".repeat(3_000), "changedFiles": ["a.ts"] })),
    ];
    let snap = of_items(items);
    let listed = |max_chars: i64| rt::json::stringify(&of_kind(&transcript_entries(&snap, within(max_chars)), Kind::Tool).unwrap().tool);
    let head = r#"{"type":"file_change","title":"Edit","status":"completed","changedFiles":["a.ts"],"detail":"d"#;
    for max_chars in [100_000, 2_000] {
        let json = listed(max_chars);
        assert!(json.starts_with(head) && json.ends_with(r#"","command":"apply"}"#), "{json}");
    }
}

/// "drill-in view shows only that agent's rows; reasoning and tools are opt-in"
#[test]
fn drill_in_shows_only_that_agents_rows() {
    let sub = transcript_entries(&two_turns(), drill("task-1"));
    let rows: Vec<_> = sub.entries.iter().map(|e| (e.kind, e.agent_id.as_deref())).collect();
    assert_eq!(rows, [(Kind::Assistant, Some("task-1")), (Kind::Tool, Some("task-1"))]);
    assert_eq!(sub.subagents, []);
    let lean = transcript_entries(&two_turns(), including(&[]));
    use Kind::*;
    assert_eq!(kinds(&lean), [User, Assistant, User, Subagent, Plan, Changes, Assistant]);
}

/// "turns selects the last N turns; shedding drops reasoning, then tool detail, then the oldest turn"
#[test]
fn turns_selects_the_last_and_shedding_goes_in_order() {
    let last = transcript_entries(&two_turns(), TranscriptOptions { turns: 1, ..whole() });
    assert_eq!(last.covered_turns, Some((2, 2)));
    assert!(last.entries.iter().all(|e| e.turn == Some(2)), "only the last turn");
    let big = ThreadSnapshotPayload {
        turns: vec![turn(), Turn { started_at: Some(stamp(10)), completed_at: Some(stamp(20)), ..turn_at("t2", 2, 10) }],
        ..of_items(vec![
            user(&"a".repeat(3000), "t1"),
            said(Role::Reasoning, &"r".repeat(3000), "t1").into(),
            assistant(&"b".repeat(3000), "t1"),
            tool("tool.completed", json!({ "itemType": "command_execution", "toolUseId": "x", "title": "t", "status": "completed", "detail": "d".repeat(3000) }), "t2").into(),
            assistant(&"c".repeat(3000), "t2"),
        ])
    };
    let shed1 = transcript_entries(&big, within(12_000));
    assert!(shed1.truncated);
    assert!(of_kind(&shed1, Kind::Reasoning).is_none(), "reasoning shed first");
    let detail = of_kind(&shed1, Kind::Tool).unwrap().tool.as_ref().unwrap().detail.as_deref().unwrap();
    assert!(str16::len(detail) < 3_000 && "d".repeat(3_000).starts_with(head_of(detail)), "tool detail shortened after reasoning");
    let shed2 = transcript_entries(&big, within(4_000));
    assert_eq!((shed2.covered_turns, shed2.truncated), (Some((2, 2)), true));
}

/// "an agent's anchor stamped with its own agentId stays in the parent view, a stamped background shell's does not; the roster decides
/// title and status"
#[test]
fn an_agents_own_stamped_anchor_stays_in_the_parent_view() {
    let own = |kind: &str, payload: Value| ThreadItem::from(owned("agent-7", row(kind, payload, "t1")));
    let snap = with_roster(
        vec![
            user("fan out", "t1"),
            own("task.started", json!({ "taskId": "agent-7", "title": "worker", "agentKind": "agent", "agentId": "agent-7" })),
            ThreadMessageItem { agent_id: Some("agent-7".into()), ..said(Role::Assistant, "sub text", "t1") }.into(),
            own("task.completed", json!({ "taskId": "agent-7", "status": "stopped", "agentKind": "agent", "agentId": "agent-7" })),
            row("task.started", json!({ "taskId": "shell-1", "title": "npm test", "agentKind": "background" }), "t1").into(),
            row("task.completed", json!({ "taskId": "shell-1", "status": "stopped" }), "t1").into(),
            // Grok stamps its background shells with their own id too; the GUI keeps no parent row for them.
            owned("grok-sh", row("task.started", json!({ "taskId": "grok-sh", "title": "sleep 5", "agentKind": "background", "agentId": "grok-sh" }), "t1")).into(),
        ],
        // agent-7 was resumed after it stopped and runs again; shell-1 has aged out of the roster.
        vec![
            listed("agent-7", RuntimeSubagentAgentKind::Agent, "worker", Status::Running),
            listed("grok-sh", RuntimeSubagentAgentKind::Background, "sleep 5", Status::Running),
        ],
    );
    let r = transcript_entries(&snap, including(&[]));
    assert_eq!(kinds(&r), [Kind::User, Kind::Subagent, Kind::Subagent]);
    assert!(!r.entries.iter().any(|e| e.agent_id.is_some()), "an anchor names its agent in subagent.id, not as an owner stamp");
    let anchors: Vec<_> = r.entries.iter().filter_map(|e| e.subagent.clone()).collect();
    assert_eq!(
        json_of(&anchors),
        json!([{ "id": "agent-7", "title": "worker", "status": "running" }, { "id": "shell-1", "title": "npm test", "status": "interrupted" }])
    );
    assert_eq!(
        json_of(&r.subagents),
        json!([{ "id": "agent-7", "title": "worker", "status": "running" }, { "id": "grok-sh", "title": "sleep 5", "status": "running" }])
    );
    let sub = transcript_entries(&snap, TranscriptOptions { include: &[], ..drill("agent-7") });
    assert_eq!(sub.entries.iter().map(|e| (e.kind, e.agent_id.as_deref())).collect::<Vec<_>>(), [(Kind::Assistant, Some("agent-7"))]);
}

/// "a plan is actionable while it is the latest one and no later message implements it"
#[test]
fn a_plan_is_actionable_until_implemented() {
    let plan = |id: &str| ThreadItem::from(row("turn.proposed.completed", json!({ "planId": id, "planMarkdown": format!("# {id}") }), "t1"));
    let plans = |items: &[ThreadItem]| -> Vec<(Option<String>, Option<bool>)> {
        let r = transcript_entries(&of_items(items.to_vec()), including(&[]));
        r.entries.into_iter().filter(|e| e.kind == Kind::Plan).map(|e| (e.text, e.actionable)).collect()
    };
    let expected = |second: bool| [(Some("# p1".to_owned()), Some(false)), (Some("# p2".to_owned()), Some(second))];
    let mut proposed = vec![user("plan it", "t1"), plan("p1"), plan("p2")];
    assert_eq!(plans(&proposed), expected(true));
    proposed.push(user("PLEASE IMPLEMENT THIS PLAN:\n# p2", "t1"));
    assert_eq!(plans(&proposed), expected(false));
}

/// "an error or warning without a detail reads the payload's message, where runtime.error keeps its text"
#[test]
fn an_error_without_a_detail_reads_the_message() {
    // Ingestion labels a warning with its own message cut to 120 characters (truncateDetail).
    let long = format!("The provider's history for this conversation could not be read: {}", "the transcript file was rotated away. ".repeat(3));
    let snap = of_items(vec![
        labelled("runtime.error", json!({ "message": "Provider process exited (code 1)", "class": "provider_error" }), Tone::Error, "Runtime error"),
        labelled("runtime.warning", json!({ "message": "History not available" }), Tone::Info, "History not available"),
        labelled("runtime.warning", json!({ "message": long }), Tone::Info, &format!("{}...", str16::slice(&long, 0, 117))),
    ]);
    let r = transcript_entries(&snap, including(&[TranscriptInclude::Activity]));
    assert_eq!(
        texts(&r),
        [(Kind::Error, Some("Runtime error: Provider process exited (code 1)")), (Kind::Warning, Some("History not available")), (Kind::Warning, Some(&long))]
    );
}

/// "a turn's opening message, written with the idle session's null turnId, is numbered through Turn.userMessageId"
#[test]
fn an_opening_message_is_numbered_through_user_message_id() {
    let items = vec![
        named(Role::User, "first", None, "user:1"),
        assistant("one", "t1"),
        named(Role::User, "second", None, "user:2"),
        assistant("two", "t2"),
    ];
    let turns = vec![
        Turn { requested_at: items[0].created_at().into(), user_message_id: Some("user:1".into()), ..turn() },
        Turn { user_message_id: Some("user:2".into()), ..turn_of("t2", 2, &items[2], &items[3]) },
    ];
    let snap = ThreadSnapshotPayload { turns, ..of_items(items) };
    let read = |turns: i64| -> Vec<(Option<String>, Option<i64>, Option<String>)> {
        let r = transcript_entries(&snap, TranscriptOptions { turns, ..including(&[]) });
        r.entries.into_iter().map(|e| (e.text, e.turn, e.turn_id)).collect()
    };
    let numbered = |text: &str, turn: i64| (Some(text.to_owned()), Some(turn), Some(format!("t{turn}")));
    assert_eq!(read(5), [numbered("first", 1), numbered("one", 1), numbered("second", 2), numbered("two", 2)]);
    assert_eq!(read(1), [numbered("second", 2), numbered("two", 2)]);
}

/// "a turn the host never started stays visible: alone, and before the first turn that did start"
#[test]
fn a_turn_never_started_stays_visible() {
    let turnless = |text: &str| ThreadItem::from(said(Role::User, text, None));
    let failed = || {
        let item = row("provider.turn.start.failed", json!({ "detail": "Attachment rejected" }), None);
        ThreadItem::from(ThreadActivityItem { tone: Tone::Error, summary: "Turn failed".into(), ..item })
    };
    let rows = |r: &TranscriptResult| r.entries.iter().map(|e| (e.kind, e.turn)).collect::<Vec<_>>();
    let never = transcript_entries(&ThreadSnapshotPayload { turns: vec![], ..of_items(vec![turnless("hi"), failed()]) }, whole());
    assert_eq!(rows(&never), [(Kind::User, None), (Kind::Error, None)]);
    assert_eq!((never.turn_count, never.covered_turns), (0, None));
    let items = vec![turnless("hi"), failed(), turnless("again"), assistant("ok", "t1")];
    let opened = items[2].created_at().to_owned();
    let started = Turn { requested_at: opened.clone(), started_at: Some(opened), user_message_id: id_of(&items[2]), ..turn() };
    let retried = ThreadSnapshotPayload { turns: vec![started], ..of_items(items) };
    assert_eq!(rows(&transcript_entries(&retried, whole())), [(Kind::User, None), (Kind::Error, None), (Kind::User, Some(1)), (Kind::Assistant, Some(1))]);
}

/// "maxChars is a hard budget: an oversized newest turn sheds its oldest rows and keeps its final reply"
#[test]
fn max_chars_is_a_hard_budget() {
    // Built in order: the fixture stamps are a module-wide counter.
    let mut items = vec![user("do it all", "t1")];
    for i in 0..300 {
        let command = format!("pnpm run step-{i} {}", "--flag ".repeat(40));
        let payload = json!({ "itemType": "command_execution", "toolUseId": format!("tu{i}"), "title": format!("Run step {i}"), "status": "completed", "command": command, "detail": "ok" });
        items.push(tool("tool.completed", payload, "t1").into());
    }
    items.push(assistant("all 300 steps done", "t1"));
    let r = transcript_entries(&of_items(items), within(40_000));
    assert!(budget_size(&r) <= 40_000, "within the budget");
    assert!(r.truncated);
    let [.., before, last] = r.entries.as_slice() else { panic!("two rows at least") };
    assert_eq!((last.kind, last.text.as_deref()), (Kind::Assistant, Some("all 300 steps done")));
    assert_eq!(before.tool.as_ref().unwrap().title, "Run step 299", "the newest rows are kept");
    assert!(of_kind(&r, Kind::User).is_none(), "the oldest rows go first");
    // A final reply that alone is over the budget keeps its head.
    let report = of_items(vec![user("report", "t1"), assistant(&"z".repeat(10_000), "t1")]);
    let capped = transcript_entries(&report, within(2_000));
    assert!(budget_size(&capped) <= 2_000, "within the budget");
    assert!(capped.truncated);
    assert_eq!(kinds(&capped), [Kind::Assistant]);
    let kept = head_of(capped.entries[0].text.as_deref().unwrap());
    assert!(kept.len() >= 1000 && kept.chars().all(|c| c == 'z'));
}

/// "at maxChars 2 000 a final reply whose JSON outgrows its code points survives within the budget"
#[test]
fn json_escapes_count_toward_the_budget() {
    // JSON escapes must count toward the public budget without dropping the final reply.
    let reply = "say \"hi\"\n".repeat(1_000);
    let r = transcript_entries(&of_items(vec![user("report", "t1"), assistant(&reply, "t1")]), within(2_000));
    assert!(r.truncated);
    assert_eq!(kinds(&r), [Kind::Assistant], "the final reply survives");
    assert!(reply.starts_with(head_of(r.entries[0].text.as_deref().unwrap())), "the head of the reply, marked as cut");
    assert!(budget_size(&r) <= 2_000, "within the budget");
}

/// "maxChars counts UTF-8 bytes: a CJK reply is cut to what fits in bytes, never through a character"
#[test]
fn max_chars_counts_utf8_bytes() {
    let reply = "漢字かな😀".repeat(2_000); // 3 bytes a character, 4 for the emoji (a surrogate pair)
    let r = transcript_entries(&of_items(vec![user("report", "t1"), assistant(&reply, "t1")]), within(2_000));
    assert_eq!(kinds(&r), [Kind::Assistant]);
    assert!(r.truncated);
    assert!(reply.starts_with(head_of(r.entries[0].text.as_deref().unwrap())), "a head of whole characters");
    assert!(budget_size(&r) <= 2_000, "within the budget, in bytes");
}

/// A roster row as the host folds it; the roster lists rows first seen first.
fn agent(i: i64, title: &str, status: Status) -> Rc<RuntimeSubagent> {
    Rc::new(RuntimeSubagent { title: title.into(), status, first_seen_at: stamp(i), ..roster_agent(&format!("task-{i}")) })
}
fn surveys(status: Status) -> Vec<Rc<RuntimeSubagent>> {
    (0..30).map(|i| agent(i, &format!("Survey package {i}: list its exports, callers and test coverage"), status)).collect()
}
const ASKED: &str = "Survey the packages, one subagent each.";
const SURVEYED: &str = "Done: every package is surveyed.";
fn one_turn(reply: &str) -> Vec<ThreadItem> {
    vec![user(ASKED, "t1"), assistant(reply, "t1")]
}
/// The last `n` of 30 tasks.
fn last_tasks(n: usize) -> Vec<String> {
    (30 - n..30).map(|i| format!("task-{i}")).collect()
}

/// "a roster over the budget is trimmed, oldest settled rows first, before any row of the latest turn"
#[test]
fn a_roster_over_the_budget_is_trimmed_first() {
    let r = transcript_entries(&with_roster(one_turn(SURVEYED), surveys(Status::Completed)), within(2_000));
    assert!(budget_size(&r) <= 2_000);
    assert_eq!(texts(&r), [(Kind::User, Some(ASKED)), (Kind::Assistant, Some(SURVEYED))]);
    assert_eq!((r.covered_turns, r.truncated, r.subagents_truncated), (Some((1, 1)), true, Some(true)));
    let kept = ids(&r);
    assert!(!kept.is_empty() && kept.len() < 30);
    assert_eq!(kept, last_tasks(kept.len()), "oldest settled rows go first");
}

/// The numbers of the rows kept: every live one, and the newest of the settled ones.
fn assert_live_then_newest_settled(r: &TranscriptResult, count: i64, live: impl Fn(&i64) -> bool) -> usize {
    let kept: Vec<i64> = ids(r).iter().map(|id| id[5..].parse().unwrap()).collect();
    let part = |all: &[i64], wanted: bool| all.iter().copied().filter(|i| live(i) == wanted).collect::<Vec<_>>();
    let all: Vec<i64> = (0..count).collect();
    assert_eq!(part(&kept, true), part(&all, true), "every running agent kept");
    let (settled, kept_settled) = (part(&all, false), part(&kept, false));
    assert_eq!(kept_settled, settled[settled.len() - kept_settled.len()..], "the newest settled rows kept");
    kept.len()
}

/// "100 long-titled subagents at 55 000: titles capped at 200 code points, every live row kept, the oldest settled ones dropped"
#[test]
fn a_hundred_long_titled_subagents() {
    let long = "調査して報告する".repeat(125); // 1 000 code points, 3 bytes each
    let live = |i: &i64| i % 10 == 3;
    let roster = (0..100).map(|i| agent(i, &format!("{i}: {long}"), if live(&i) { Status::Running } else { Status::Completed })).collect();
    let r = transcript_entries(&with_roster(one_turn(SURVEYED), roster), within(55_000));
    assert!(budget_size(&r) <= 55_000, "within the budget ({})", budget_size(&r));
    assert_eq!(kinds(&r), [Kind::User, Kind::Assistant], "the turn's rows are all there");
    let capped = |title: &str| title.chars().count() == 200 && title.ends_with('…');
    assert!(r.subagents.iter().all(|s| capped(s.title.as_deref().unwrap())), "every title cut to 200 code points, the cut marked");
    assert_eq!(r.subagents_truncated, Some(true));
    assert!(assert_live_then_newest_settled(&r, 100, live) < 100, "some settled rows dropped");
}

/// "a result at exactly maxChars bytes remains whole; one byte less requires truncation"
#[test]
fn a_result_at_exactly_max_chars_remains_whole() {
    let reply = "y".repeat(5_000);
    let items = one_turn(&reply);
    let expected = json!({
        "entries": [
            { "turn": 1, "turnId": "t1", "kind": "user", "createdAt": items[0].created_at(), "text": ASKED },
            { "turn": 1, "turnId": "t1", "kind": "assistant", "createdAt": items[1].created_at(), "text": reply }
        ],
        "turnCount": 1, "olderTurns": 0, "coveredTurns": [1, 1], "truncated": false,
        "subagents": [{ "id": "task-0", "title": "Survey package 0", "status": "completed" }, { "id": "task-1", "title": "Survey package 1", "status": "running" }]
    });
    let snap = with_roster(items, vec![agent(0, "Survey package 0", Status::Completed), agent(1, "Survey package 1", Status::Running)]);
    let size = result_bytes(&expected);
    assert_eq!(json_of(&transcript_entries(&snap, within(size))), expected);
    let over = transcript_entries(&snap, within(size - 1));
    assert!(over.truncated);
    assert!(budget_size(&over) < size);
}

/// "30 running agents beside one short turn: the user row and the reply come back whole, the roster takes the rest"
#[test]
fn thirty_running_agents_beside_one_short_turn() {
    let r = transcript_entries(&with_roster(one_turn(SURVEYED), surveys(Status::Running)), within(2_000));
    assert!(budget_size(&r) <= 2_000);
    assert_eq!(texts(&r), [(Kind::User, Some(ASKED)), (Kind::Assistant, Some(SURVEYED))]);
    let kept = ids(&r);
    assert!(!kept.is_empty() && kept.len() < 30);
    assert_eq!(r.subagents_truncated, Some(true));
    assert_eq!(kept, last_tasks(kept.len()), "oldest live rows go first when all rows are live");
}

/// "coveredTurns names only turns with rows present: null when the window shows none"
#[test]
fn covered_turns_names_only_turns_with_rows() {
    // A drill-in on an agent that worked only in the first turn, reading the last one.
    let items = vec![
        user("one", "t1"),
        ThreadMessageItem { agent_id: Some("task-1".into()), ..said(Role::Assistant, "sub", "t1") }.into(),
        user("two", "t2"),
    ];
    let snap = ThreadSnapshotPayload { turns: vec![turn(), turn_of("t2", 2, &items[2], &items[2])], ..of_items(items) };
    let r = transcript_entries(&snap, TranscriptOptions { turns: 1, ..drill("task-1") });
    assert_eq!((r.entries, r.covered_turns, r.turn_count), (vec![], None, 2));
}

/// "a latest turn whose newest row is a tool call with a 16 KB command: that row stays, its command cut to fit"
#[test]
fn a_huge_command_is_cut_to_fit() {
    let command = format!("cat > fixture.json <<'EOF'\n{}EOF", "{\"k\": 1},\n".repeat(1_600));
    let started = json!({ "itemType": "command_execution", "toolUseId": "big", "title": "Write fixture", "command": command, "status": "inProgress" });
    let r = transcript_entries(&of_items(vec![user("Write the fixture file.", "t1"), tool("tool.started", started, "t1").into()]), within(2_000));
    assert!(budget_size(&r) <= 2_000, "within the budget ({})", budget_size(&r));
    assert_eq!((r.truncated, r.covered_turns), (true, Some((1, 1))));
    let tool = of_kind(&r, Kind::Tool).expect("the newest row stays").tool.as_ref().unwrap();
    assert!(command.starts_with(head_of(tool.command.as_deref().unwrap())), "its command, cut and marked");
    assert_eq!(tool.title, "Write fixture", "its title, shorter, untouched");
}

/// "a running turn whose newest row is a 60-file patch: that row stays, its file list capped to a head and a count of the rest"
#[test]
fn a_sixty_file_patch_keeps_a_head_and_a_count() {
    // It came back as an 80-byte result with no entries: only strings could be cut.
    let paths: Vec<String> = (0..60).map(|i| format!("packages/ui/src/components/agent-chat/timeline/row-{i}.tsx")).collect();
    let patch = json!({ "itemType": "file_change", "toolUseId": "patch", "title": "Edit 60 files", "status": "inProgress", "changedFiles": paths });
    let r = transcript_entries(&of_items(vec![user("Rename the timeline rows.", "t1"), tool("tool.started", patch, "t1").into()]), within(2_000));
    assert!(budget_size(&r) <= 2_000, "within the budget ({})", budget_size(&r));
    let changed = of_kind(&r, Kind::Tool).and_then(|e| e.tool.as_ref()?.changed_files.as_ref()).expect("the patch row stays");
    let (marker, kept) = changed.split_last().unwrap();
    assert_eq!(kept, &paths[..kept.len()], "a head of the list ({} paths)", kept.len());
    assert_eq!(*marker, format!("…{} more files", 60 - kept.len()), "then a count of the rest");
    assert_eq!((r.truncated, r.covered_turns), (true, Some((1, 1))));
}

/// "a turn whose newest row is a 1 500-file checkpoint: that row stays, its files capped, the rest counted with their line totals"
#[test]
fn a_huge_checkpoint_keeps_a_head_and_line_totals() {
    // It came back with no entries and 16 181 of 19 680 bytes unused.
    let file = |i: i64| CheckpointFile { path: format!("src/generated/schema/table_{i}.ts"), additions: (i % 7) + 1, deletions: i % 3, origin: rt::Origin::new() };
    let files: Vec<CheckpointFile> = (0..1_500).map(file).collect();
    let done = json!({ "itemType": "command_execution", "toolUseId": "gen", "title": "Generate", "command": "pnpm codegen", "status": "completed", "detail": "done" });
    let items = vec![user("Regenerate the schema.", "t1"), tool("tool.completed", done, "t1").into()];
    let checkpoints = vec![checkpoint(files.clone(), after(&items))];
    let r = transcript_entries(&ThreadSnapshotPayload { checkpoints, ..with_roster(items, surveys(Status::Completed)) }, within(20_000));
    assert!(budget_size(&r) <= 20_000, "within the budget ({})", budget_size(&r));
    let (marker, kept) = of_kind(&r, Kind::Changes).and_then(|e| e.files.as_ref()?.split_last()).expect("the checkpoint row stays");
    let rest = &files[kept.len()..];
    assert_eq!(json_of(&kept), json_of(&&files[..kept.len()]), "a head of the files ({})", kept.len());
    let totals = TranscriptFileChange {
        path: format!("…{} more files", rest.len()),
        additions: rest.iter().map(|f| f.additions).sum(),
        deletions: rest.iter().map(|f| f.deletions).sum(),
    };
    assert_eq!(*marker, totals, "then the rest, counted, with their line totals");
    assert_eq!((r.subagents.len(), r.subagents_truncated), (30, None), "the roster remains whole");
}

/// "dropping an oversized prompt leaves room for all live agents and the newest settled agents"
#[test]
fn dropping_an_oversized_prompt_leaves_room_for_the_roster() {
    // The reviewer's case: the 30 KB prompt went, the reply stayed, and 29 614 of 39 680 bytes sat unused.
    let live = |i: &i64| i % 4 == 0;
    let title = |i: i64| format!("Agent {i}: {}", "reviewing the migration plan ".repeat(3));
    let roster = (0..400).map(|i| agent(i, &title(i), if live(&i) { Status::Running } else { Status::Completed })).collect();
    let snap = with_roster(vec![user(&"u".repeat(30_000), "t1"), assistant("Done.", "t1")], roster);
    let r = transcript_entries(&snap, within(40_000));
    assert!(budget_size(&r) <= 40_000, "within the budget ({})", budget_size(&r));
    assert_eq!(texts(&r), [(Kind::Assistant, Some("Done."))], "the 30 KB prompt went, the reply stayed");
    assert!(r.subagents.len() > 100, "all 100 live agents fit with settled agents after the prompt is removed");
    assert_live_then_newest_settled(&r, 400, live);
}

/// "reasoning goes before tool detail: when dropping it is enough, every tool keeps its whole detail"
#[test]
fn reasoning_goes_before_tool_detail() {
    let detail = "x".repeat(1_500);
    let built = json!({ "itemType": "command_execution", "toolUseId": "b", "title": "Build", "command": "pnpm build", "status": "completed", "detail": detail });
    let snap = of_items(vec![
        user("Check the build.", "t1"),
        said(Role::Reasoning, &"r".repeat(3_000), "t1").into(),
        tool("tool.completed", built, "t1").into(),
        assistant("Green.", "t1"),
    ]);
    let r = transcript_entries(&snap, within(2_500));
    assert!(r.truncated);
    assert_eq!(kinds(&r), [Kind::User, Kind::Tool, Kind::Assistant], "only the reasoning went");
    assert_eq!(r.entries[1].tool.as_ref().unwrap().detail, Some(detail), "the tool keeps its whole detail");
}

/// "the spared row is the latest turn's reply, not a newer row after it: a budget for one row keeps the reply"
#[test]
fn the_spared_row_is_the_latest_turns_reply() {
    let items = vec![user("Tidy the imports.", "t1"), assistant("Tidied thirty files.", "t1")];
    let files = (0..30).map(|i| CheckpointFile { path: format!("src/module-{i}/index.ts"), additions: 2, deletions: 2, origin: rt::Origin::new() }).collect();
    let checkpoints = vec![checkpoint(files, after(&items))];
    let r = transcript_entries(&ThreadSnapshotPayload { checkpoints, ..of_items(items) }, within(2_000));
    assert_eq!(texts(&r), [(Kind::Assistant, Some("Tidied thirty files."))], "the reply, not the newer checkpoint");
}

// Older history: before_turn, older_turns, the turnless rows' range, merged pages, unavailable turns.

/// `n` started turns, each an opening message and a reply, built in order: the fixture's stamps rise with the log.
fn turns_of(n: i64) -> ThreadSnapshotPayload {
    let (mut turns, mut items) = (Vec::new(), Vec::new());
    for t in 1..=n {
        let id = format!("t{t}");
        let (ask, reply) = (user(&format!("ask {t}"), &id), assistant(&format!("reply {t}"), &id));
        turns.push(turn_of(&id, t, &ask, &reply));
        items.extend([ask, reply]);
    }
    ThreadSnapshotPayload { turns, ..of_items(items) }
}

/// "beforeTurn reads the turns just before it; olderTurns counts the started turns before the range"
#[test]
fn before_turn_reads_the_turns_just_before_it() {
    let snap = turns_of(6);
    let read = |turns: i64, before_turn: Option<i64>| transcript_entries(&snap, TranscriptOptions { turns, before_turn, ..whole() });
    let r = read(2, Some(5));
    let rows: Vec<_> = r.entries.iter().map(|e| (e.turn.unwrap(), e.text.as_deref().unwrap())).collect();
    assert_eq!(rows, [(3, "ask 3"), (3, "reply 3"), (4, "ask 4"), (4, "reply 4")]);
    assert_eq!((r.turn_count, r.older_turns, r.covered_turns), (6, 2, Some((3, 4))));
    let older = |r: TranscriptResult| (r.older_turns, r.covered_turns);
    assert_eq!(older(read(2, None)), (4, Some((5, 6))));
    assert_eq!(older(read(2, Some(7))), (4, Some((5, 6))), "beforeTurn turnCount + 1 reads the latest turns");
    assert_eq!(older(read(9, Some(3))), (0, Some((1, 2))), "a range from turn 1 has none older");
    assert_eq!(transcript_entries(&ThreadSnapshotPayload { turns: vec![], ..snapshot() }, TranscriptOptions { turns: 3, ..whole() }).older_turns, 0);
}

/// "a row with no turn belongs to the range by its time: from the first turn's request (from the very start at turn 1), before the next
/// turn's"
#[test]
fn a_turnless_row_belongs_to_the_range_by_its_time() {
    let failed = |label: &str| {
        let item = row("provider.turn.start.failed", json!({ "detail": label }), None);
        ThreadActivityItem { tone: Tone::Error, summary: "Turn failed".into(), ..item }
    };
    let mut items: Vec<ThreadItem> = vec![failed("f0").into()];
    let mut turns = Vec::new();
    for t in 1..=3 {
        let id = format!("t{t}");
        let ask = user(&format!("ask {t}"), &id);
        turns.push(turn_of(&id, t, &ask, &ask));
        items.extend([ask, assistant(&format!("reply {t}"), &id), failed(&format!("f{t}")).into()]);
    }
    // A failure stamped at the very instant turn 3 was requested lies on turn 3's side of the boundary.
    items.push(ThreadActivityItem { created_at: turns[2].requested_at.clone(), ..failed("at 3") }.into());
    let snap = ThreadSnapshotPayload { turns, ..of_items(items) };
    let texts = |before_turn: Option<i64>| -> Vec<String> {
        let r = transcript_entries(&snap, TranscriptOptions { turns: 1, before_turn, ..whole() });
        r.entries.into_iter().filter_map(|e| e.text).collect()
    };
    assert_eq!(texts(Some(2)), ["Turn failed: f0", "ask 1", "reply 1", "Turn failed: f1"], "turn 1: from the very start, up to turn 2's request");
    assert_eq!(texts(Some(3)), ["ask 2", "reply 2", "Turn failed: f2"], "turn 2: from its request, before turn 3's");
    let latest: HashSet<String> = texts(None).into_iter().collect();
    let expected = ["ask 3", "reply 3", "Turn failed: f3", "Turn failed: at 3"].map(str::to_owned);
    assert_eq!(latest, HashSet::from(expected), "the latest turn: from its request on, with no end");
}

/// "a historical call start and retained completion project as one entry at the start time in its latest state"
#[test]
fn a_historical_start_and_a_retained_completion_are_one_entry() {
    let ask = named(Role::User, "Run the suite.", None, "ask-2");
    let started = ThreadItem::from(tool("tool.started", json!({ "itemType": "command_execution", "toolUseId": "tu1", "title": "pnpm test", "command": "pnpm test", "status": "inProgress" }), "t2"));
    let completed = ThreadItem::from(tool("tool.completed", json!({ "itemType": "command_execution", "toolUseId": "tu1", "title": "pnpm test", "status": "completed", "detail": "ok" }), "t2"));
    let reply = assistant("Green.", "t2");
    let turns = vec![turn_at("t1", 1, 0), Turn { user_message_id: id_of(&ask), ..turn_of("t2", 2, &ask, &reply) }];
    let window = vec![completed.clone(), reply.clone()];
    // The page holds the turn's opening: its prompt and the call's first row.
    let merged = ThreadSnapshotPayload { turns, ..of_items(vec![ask, started.clone(), completed, reply]) };
    let r = transcript_entries(&merged, TranscriptOptions { turns: 1, window_items: Some(&window), ..whole() });
    let rows: Vec<_> = r.entries.iter().map(|e| (e.kind, e.turn)).collect();
    assert_eq!(rows, [(Kind::User, Some(2)), (Kind::Tool, Some(2)), (Kind::Assistant, Some(2))]);
    assert_eq!(r.entries[1].created_at, started.created_at(), "the call's row sits at its start");
    assert_eq!(
        json_of(&r.entries[1].tool),
        json!({ "type": "command_execution", "title": "pnpm test", "status": "completed", "command": "pnpm test", "detail": "ok" }),
        "folded from its start, the window's completion last"
    );
}

/// "the actionable plan is judged on the window: a plan only a page holds has aged out, and is not the one implement_plan would send"
#[test]
fn the_actionable_plan_is_judged_on_the_window() {
    let plan = ThreadItem::from(row("turn.proposed.completed", json!({ "planId": "p1", "planMarkdown": "# Old plan" }), "t1"));
    let later = user("Something else first.", "t2");
    let turns = vec![Turn { requested_at: plan.created_at().into(), ..turn() }, turn_of("t2", 2, &later, &later)];
    let window = [later.clone()];
    let snap = ThreadSnapshotPayload { turns, ..of_items(vec![plan, later]) };
    let actionable = |window_items: Option<&[ThreadItem]>| {
        of_kind(&transcript_entries(&snap, TranscriptOptions { window_items, ..whole() }), Kind::Plan).unwrap().actionable
    };
    assert_eq!(actionable(Some(&window)), Some(false));
    assert_eq!(actionable(Some(&snap.items)), Some(true), "the same plan in the window is actionable, as the host says");
    assert_eq!(actionable(None), Some(true), "without window_items, the snapshot's items are the window");
}

/// "unavailable turns reserve room for their hint at the whole-result byte boundary"
#[test]
fn unavailable_turns_reserve_room_for_their_hint() {
    let hint = "Turn 1 could not be read whole: older turns are unavailable on this host right now. Try again later.";
    let unavailable = TranscriptUnavailable { turns: (1, 1), hint: hint.into() };
    let reply = "r".repeat(5_000);
    let items = one_turn(&reply);
    let expected = json!({
        "entries": [
            { "turn": 1, "turnId": "t1", "kind": "user", "createdAt": items[0].created_at(), "text": ASKED },
            { "turn": 1, "turnId": "t1", "kind": "assistant", "createdAt": items[1].created_at(), "text": reply }
        ],
        "turnCount": 1, "olderTurns": 0, "coveredTurns": [1, 1], "unavailableTurns": [1, 1], "truncated": false, "subagents": []
    });
    let snap = of_items(items);
    let hinted = |result: &Value| {
        let mut result = result.clone();
        result["hint"] = hint.into();
        result_bytes(&result)
    };
    let exact = hinted(&expected);
    let read = |max_chars: i64| transcript_entries(&snap, TranscriptOptions { unavailable: Some(&unavailable), ..within(max_chars) });
    assert_eq!(json_of(&read(exact)), expected);
    let over = read(exact - 1);
    assert!(over.truncated);
    assert!(hinted(&json_of(&over)) < exact);
    assert_eq!(over.unavailable_turns, Some((1, 1)));
    let plain = transcript_entries(&snap, within(exact - 1));
    assert!(!plain.truncated, "without unavailable turns the same budget holds the result whole");
}

// Transcript details: command output, failed hooks, commentary, the compaction rule.

/// The item as every read serves it (§5.6 slimming, `truncated` stamped where it cut).
fn slimmed(item: &ThreadItem) -> ThreadItem {
    match item {
        ThreadItem::Activity(a) => ThreadActivityItem { payload: slim_activity_payload(&a.payload).into_owned(), ..ThreadActivityItem::clone(a) }.into(),
        ThreadItem::Message(_) => item.clone(),
    }
}
/// A call's rows, slimmed, folded into its one entry.
fn tool_entry(items: &[&ThreadItem]) -> TranscriptEntry {
    let r = transcript_entries(&of_items(items.iter().map(|item| slimmed(item)).collect()), whole());
    of_kind(&r, Kind::Tool).unwrap().clone()
}
fn output_item_id(items: &[&ThreadItem]) -> Option<String> {
    tool_entry(items).output_item_id
}

/// "a Grok-shaped command whose detail repeats the command shows its output, and an echo with no output never clears it"
#[test]
fn a_grok_command_shows_its_output_not_its_echo() {
    // Grok's ACP call, as the normaliser writes it (fixture grok/03b): `detail` repeats the command, which rides only in `data`. The
    // first `tool_call` frame carries no ACP `kind` yet; the updates say `kind: "execute"` and carry the output in `rawOutput` and in ACP
    // `content` blocks, which the read's slimming turns into one preview line.
    let started = ThreadItem::from(tool("tool.started", json!({
        "itemType": "command_execution", "toolUseId": "call-1", "title": "run_terminal_command", "status": "inProgress", "detail": "echo hi",
        "data": { "toolUseId": "call-1", "command": "echo hi", "vendorTool": "run_terminal_command", "readOnly": false, "rawInput": { "command": "echo hi", "description": "Print hi to stdout" } }
    }), "t1"));
    let call = |kind: &str, status: &str, output: Option<&str>| {
        let mut data = json!({ "toolUseId": "call-1", "kind": "execute", "command": "echo hi", "rawInput": { "command": "echo hi" } });
        if let Some(text) = output {
            data["rawOutput"] = json!({ "type": "Bash", "output_for_prompt": text, "exit_code": 0 });
            data["content"] = json!([{ "type": "content", "content": { "type": "text", "text": text } }]);
        }
        let payload = json!({ "itemType": "command_execution", "toolUseId": "call-1", "title": "Execute `echo hi`", "status": status, "detail": "echo hi", "data": data });
        ThreadItem::from(tool(kind, payload, "t1"))
    };
    let command = |title: &str, status: &str, detail: Option<&str>| {
        Some(TranscriptTool {
            r#type: "command_execution".into(),
            title: title.into(),
            status: status.into(),
            command: Some("echo hi".into()),
            detail: detail.map(str::to_owned),
            ..Default::default()
        })
    };
    assert_eq!(tool_entry(&[&started]).tool, command("run_terminal_command", "inProgress", None));
    // A later echo-only completion must not erase the update's output or turn its command echo into output.
    let completed = tool_entry(&[&started, &call("tool.updated", "inProgress", Some("partial\n")), &call("tool.completed", "completed", None)]);
    assert_eq!(completed.tool, command("Execute `echo hi`", "completed", Some("partial")));
}

/// A `pnpm test` call's row; `data` only when given.
fn suite(kind: &str, status: &str, data: Option<Value>) -> ThreadItem {
    let mut payload = json!({ "itemType": "command_execution", "toolUseId": "call-1", "title": "pnpm test", "status": status });
    if let Some(data) = data {
        payload["data"] = data;
    }
    tool(kind, payload, "t1").into()
}
fn passed(count: usize) -> Value {
    let output: String = (0..count).map(|i| format!("test {i} passed\n")).collect();
    json!({ "item": { "command": "pnpm test", "aggregatedOutput": output } })
}

/// "outputItemId names the call's completion when the read cut it — the row the GUI's "Load full output" reads"
#[test]
fn output_item_id_names_the_cut_completion() {
    let started = suite("tool.started", "inProgress", None);
    let completed = suite("tool.completed", "completed", Some(passed(200)));
    // The completion's output was cut to its first line on the way out: its id is where the whole of it is.
    let whole = tool_entry(&[&started, &completed]);
    assert_eq!(whole.output_item_id, id_of(&completed));
    assert_eq!(whole.tool.unwrap().detail.as_deref(), Some("test 0 passed"), "the detail is still the wire's preview");
    // Nothing cut, no field at all.
    assert_eq!(output_item_id(&[&started, &suite("tool.completed", "completed", None)]), None);
}

/// "without streamed output, outputItemId is never an update: ingestion stores it already cut, so its item holds nothing the row does
/// not"
#[test]
fn output_item_id_is_never_an_update() {
    let started = || suite("tool.started", "inProgress", None);
    // A running call's update, as ingestion persists it (§5.6: a `tool.updated` row is written already slimmed): what
    // `GET …/items/:itemId` would serve for it is the preview again, `truncated` and all.
    let stored = slimmed(&suite("tool.updated", "inProgress", Some(passed(50))));
    // So a running call offers no id, and a completion the read did not cut leaves none behind an update either.
    assert_eq!(output_item_id(&[&started(), &stored]), None);
    assert_eq!(output_item_id(&[&started(), &stored, &suite("tool.completed", "completed", None)]), None);
    // Once the completion lands whole, its id is the one.
    let completed = suite("tool.completed", "completed", Some(passed(50)));
    assert_eq!(output_item_id(&[&started(), &stored, &completed]), id_of(&completed));
}

/// "without streamed output, outputItemId is never a call's start, where the read cut its input, not its output; a denial the read cut is
/// offered"
#[test]
fn output_item_id_is_never_a_start_but_may_be_a_denial() {
    // Grok's first frame, as the normaliser writes it (fixture grok/03b): its data is cut to the allow-list on the wire.
    let started = ThreadItem::from(tool("tool.started", json!({
        "itemType": "command_execution", "toolUseId": "call-1", "title": "run_terminal_command", "status": "inProgress", "detail": "echo hi",
        "data": { "toolUseId": "call-1", "command": "echo hi", "vendorTool": "run_terminal_command", "readOnly": false, "rawInput": { "command": "echo hi" } }
    }), "t1"));
    assert_eq!(output_item_id(&[&started]), None, "a call that has only started offers nothing");
    let denied = json!({ "itemType": "command_execution", "toolUseId": "call-1", "title": "rm -rf build", "data": { "reason": "x".repeat(20_000) } });
    let denied = ThreadItem::from(tool("tool.denied", denied, "t1"));
    assert_eq!(output_item_id(&[&started, &denied]), id_of(&denied));
}

/// "a call that streamed output offers its latest row as outputItemId, where no completion was cut"
#[test]
fn a_streamed_call_offers_its_latest_row() {
    let chunk_of = |call: &str, delta: &str| ThreadItem::from(tool("tool.output", json!({ "toolUseId": call, "streamKind": "command_output", "delta": delta }), "t1"));
    let chunk = |delta: &str| chunk_of("call-1", delta);
    let started = suite("tool.started", "inProgress", Some(json!({ "item": { "type": "commandExecution", "command": "pnpm test", "aggregatedOutput": null } })));
    // A running call's output so far exists only as chunks: its latest row (the start, then the latest update) is offered.
    assert_eq!(output_item_id(&[&started, &chunk("test 0 passed\n")]), id_of(&started));
    let update = suite("tool.updated", "inProgress", Some(passed(1)));
    assert_eq!(output_item_id(&[&started, &chunk("test 0 passed\n"), &update, &chunk("test 1 passed\n")]), id_of(&update));
    // A completion the read did not cut is the latest row too.
    let done = suite("tool.completed", "completed", None);
    assert_eq!(output_item_id(&[&started, &chunk("test 0 passed\n"), &done]), id_of(&done));
    // Another call's chunks are not this call's output.
    assert_eq!(output_item_id(&[&started, &chunk_of("call-2", "x")]), None);
    // The chunk rows themselves never become entries.
    let read = transcript_entries(&of_items(vec![started, chunk("a\n"), chunk("b\n")]), whole());
    assert_eq!(kinds(&read), [Kind::Tool]);
}

/// A row of the background shell `task-1`, as the Claude normaliser writes it: its own item, stamped with the task as the agent.
fn shell(kind: &str, payload: Value, turn_id: &str, n: i64) -> ThreadItem {
    let mut fields = json!({ "toolUseId": "bgshell:task-1" });
    rt::json::spread(fields.as_object_mut().unwrap(), &payload);
    at(n, owned("task-1", tool(kind, fields, turn_id))).into()
}
/// A message under an id of its own, written at `stamp(n)`.
fn asked_at(text: &str, turn_id: &str, id: &str, n: i64) -> ThreadItem {
    ThreadMessageItem { id: id.into(), created_at: stamp(n), ..said(Role::User, text, turn_id) }.into()
}

/// "a background shell's row, in its own drill-in, offers outputItemId — its chunks count wherever its turn range ends"
#[test]
fn a_background_shells_chunks_count_wherever_the_range_ends() {
    // It outlives the turn that launched it, so its chunks carry whichever turn is live when they arrive.
    let mut data = json!({ "toolName": "Bash", "input": { "command": "make" }, "background": true });
    let started = shell("tool.started", json!({ "itemType": "command_execution", "title": "Background shell", "status": "inProgress", "data": data }), "t1", 2);
    let early = shell("tool.output", json!({ "streamKind": "command_output", "delta": "building\n" }), "t2", 5);
    let items = vec![asked_at("build it", "t1", "u1", 1), started.clone(), asked_at("meanwhile…", "t2", "u2", 4), early];
    let running = ThreadSnapshotPayload { turns: vec![turn_at("t1", 1, 1), turn_at("t2", 2, 4)], ..of_items(items) };
    let state = |r: &TranscriptResult| {
        let e = of_kind(r, Kind::Tool).unwrap();
        (e.tool.as_ref().unwrap().status.clone(), e.output_item_id.clone())
    };
    // Turn 1 alone holds the shell's start; its only chunk arrived in turn 2: the call still has streamed output.
    let first = transcript_entries(&running, TranscriptOptions { turns: 1, before_turn: Some(2), ..drill("task-1") });
    assert_eq!(state(&first), ("inProgress".into(), id_of(&started)));
    // The parent view leaves the shell's rows out, as the GUI's timeline does.
    assert!(of_kind(&transcript_entries(&running, whole()), Kind::Tool).is_none());
    // Settled: the completion (cut on the wire, though its data holds no output) is the id.
    data["exitCode"] = 0.into();
    let completed = shell("tool.completed", json!({ "itemType": "command_execution", "title": "Background shell", "status": "completed", "data": data }), "t2", 6);
    let items = running.items.iter().chain([&completed]).map(slimmed).collect();
    let settled = ThreadSnapshotPayload { items, ..running };
    assert_eq!(state(&transcript_entries(&settled, drill("task-1"))), ("completed".into(), id_of(&completed)));
}

/// "only a command's streamed output counts: a file change streaming its result's text offers nothing more"
#[test]
fn a_file_changes_stream_offers_nothing() {
    // Claude streams every Edit/Write result as `file_change_output` ("File created successfully at: …", fixture 14a): that is no
    // command's output, and read_tool_output never answers it as one.
    let write = |kind: &str, status: &str| ThreadItem::from(tool(kind, json!({ "itemType": "file_change", "toolUseId": "w1", "title": "Write", "status": status }), "t1"));
    let chunk = json!({ "toolUseId": "w1", "streamKind": "file_change_output", "delta": "File created successfully at: /w/c.txt" });
    let chunk = ThreadItem::from(tool("tool.output", chunk, "t1"));
    assert_eq!(output_item_id(&[&write("tool.started", "inProgress"), &chunk]), None);
    assert_eq!(output_item_id(&[&write("tool.started", "inProgress"), &chunk, &write("tool.completed", "completed")]), None);
    // A command's chunk still counts.
    let bash = ThreadItem::from(tool("tool.started", json!({ "itemType": "command_execution", "toolUseId": "b1", "title": "Bash", "status": "inProgress" }), "t1"));
    let out = ThreadItem::from(tool("tool.output", json!({ "toolUseId": "b1", "streamKind": "command_output", "delta": "ok\n" }), "t1"));
    assert_eq!(output_item_id(&[&bash, &out]), id_of(&bash));
}

/// "in a drill-in, a command whose rows retention dropped is an entry built from its latest chunk in the range"
#[test]
fn a_command_without_rows_is_built_from_its_latest_chunk() {
    // A background shell whose rows are gone from the view (its opening row past the cap retention keeps running work's within), so only
    // its latest chunks are left; no roster row names it here.
    let chunk = |n: i64, turn_id: &str, stream_kind: &str| {
        let ThreadItem::Activity(a) = shell("tool.output", json!({ "streamKind": stream_kind, "delta": format!("line {n}\n") }), turn_id, 10 + n) else { unreachable!() };
        ThreadItem::from(ThreadActivityItem { summary: "Tool output".into(), ..ThreadActivityItem::clone(&a) })
    };
    let turns = || vec![turn_at("t1", 1, 1), turn_at("t2", 2, 20)];
    let items = vec![
        asked_at("build it", "t1", "u1", 1),
        chunk(1, "t1", "command_output"),
        chunk(2, "t1", "command_output"),
        asked_at("meanwhile…", "t2", "u2", 20),
        chunk(15, "t2", "command_output"),
    ];
    let snap = ThreadSnapshotPayload { turns: turns(), ..of_items(items) };
    let tools = |opts: TranscriptOptions<'_>| -> Vec<TranscriptEntry> {
        transcript_entries(&snap, opts).entries.into_iter().filter(|e| e.kind == Kind::Tool).collect()
    };
    // One entry per call.
    assert_eq!(
        json_of(&tools(drill("task-1"))),
        json!([{
            "turn": 2, "turnId": "t2", "kind": "tool", "createdAt": snap.items[4].created_at(), "agentId": "task-1",
            "tool": { "type": "command_execution", "title": "Tool output", "status": "inProgress" }, "outputItemId": snap.items[4].id()
        }])
    );
    // The range decides which chunk: reading turn 1 alone, its latest chunk there.
    let first = tools(TranscriptOptions { turns: 1, before_turn: Some(2), ..drill("task-1") });
    assert_eq!((first[0].turn, &first[0].output_item_id), (Some(1), &id_of(&snap.items[2])));
    // Not without "tools", and never for a file change's chunks.
    assert_eq!(tools(TranscriptOptions { include: &[TranscriptInclude::Activity], ..drill("task-1") }), []);
    let edits = ThreadSnapshotPayload { turns: turns(), ..of_items(vec![chunk(1, "t1", "file_change_output")]) };
    assert_eq!(transcript_entries(&edits, drill("task-1")).entries, []);
}

/// "a background task's chunk-built entry is titled from its roster row; a subagent's roster row names none of its calls"
#[test]
fn a_chunk_built_entry_is_titled_from_a_background_tasks_row() {
    use RuntimeSubagentAgentKind::{Agent, Background};
    // A dev server whose opening row is gone from the view (past the retention cap on running work): its chunks alone.
    let chunk = |n: i64| {
        let ThreadItem::Activity(a) = shell("tool.output", json!({ "streamKind": "command_output", "delta": format!("request {n} served\n") }), "t2", 10 + n) else { unreachable!() };
        ThreadItem::from(ThreadActivityItem { summary: "Tool output".into(), ..ThreadActivityItem::clone(&a) })
    };
    let title_of = |named: Option<(RuntimeSubagentAgentKind, &str)>, extra: Vec<ThreadItem>| {
        let roster = named.into_iter().map(|(kind, title)| listed("task-1", kind, title, Status::Running)).collect();
        let items = extra.into_iter().chain([chunk(1), chunk(2)]).collect();
        let snap = ThreadSnapshotPayload { turns: vec![turn_at("t1", 1, 1), turn_at("t2", 2, 10)], ..with_roster(items, roster) };
        let r = transcript_entries(&snap, TranscriptOptions { turns: 1, ..drill("task-1") });
        of_kind(&r, Kind::Tool).unwrap().tool.clone().unwrap().title
    };
    // A background task is one command: its roster row (the shell's description, or the command itself) names it.
    assert_eq!(title_of(Some((Background, "npm run dev")), vec![]), "npm run dev");
    // A subagent runs many calls, and its row names none of them.
    assert_eq!(title_of(Some((Agent, "Explore the repo")), vec![]), "Tool output");
    assert_eq!(title_of(None, vec![]), "Tool output");
    // The roster titles a task with its own id when nothing else named it: that names nothing.
    assert_eq!(title_of(Some((Background, "task-1")), vec![]), "Tool output");
    // A row of the call elsewhere in the view still says more: its title first, then the roster's, then its command.
    let earlier = |title: Option<&str>| {
        let mut payload = json!({ "itemType": "command_execution", "status": "inProgress", "data": { "command": "npm run dev -- --port 3000" } });
        if let Some(title) = title {
            payload["title"] = title.into();
        }
        vec![shell("tool.started", payload, "t1", 2)]
    };
    assert_eq!(title_of(Some((Background, "npm run dev")), earlier(Some("Background shell"))), "Background shell");
    assert_eq!(title_of(Some((Background, "npm run dev")), earlier(None)), "npm run dev");
    assert_eq!(title_of(Some((Agent, "Explore the repo")), earlier(None)), "npm run dev -- --port 3000");
}

/// "a chunk-built entry takes the call's title, command and end from its rows in the view, outside the range"
#[test]
fn a_chunk_built_entry_takes_the_calls_facts() {
    let turns = || vec![turn_at("t1", 1, 1), turn_at("t2", 2, 10), turn_at("t3", 3, 20)];
    let started = shell("tool.started", json!({ "itemType": "command_execution", "title": "Background shell", "status": "inProgress", "data": { "command": "make" } }), "t1", 2);
    let out = shell("tool.output", json!({ "streamKind": "command_output", "delta": "building\n" }), "t2", 11);
    let done = shell("tool.completed", json!({ "itemType": "command_execution", "title": "Background shell", "status": "failed", "data": { "command": "make", "exitCode": 2 } }), "t3", 21);
    let read = |items: Vec<ThreadItem>| {
        let snap = ThreadSnapshotPayload { turns: turns(), ..of_items(items) };
        of_kind(&transcript_entries(&snap, TranscriptOptions { turns: 1, before_turn: Some(3), ..drill("task-1") }), Kind::Tool).unwrap().clone()
    };
    let make = |status: &str| json!({ "type": "command_execution", "title": "Background shell", "status": status, "command": "make" });
    // Turn 2 holds only the chunk; the start (turn 1) and the end (turn 3) are in the view.
    assert_eq!(json_of(&read(vec![started.clone(), out.clone(), done]).tool), make("failed"));
    let running = read(vec![started, out.clone()]);
    assert_eq!(json_of(&running.tool), make("inProgress"));
    assert_eq!(running.output_item_id, id_of(&out));
}

/// A subagent's Bash call, its rows as the Claude adapter writes them, with one chunk of its output (the 4th) before its completion
/// (the 5th).
fn subagent_call(chunk_agent_id: Option<&str>) -> Vec<ThreadItem> {
    let call = |kind: &str, status: &str| {
        let payload = json!({ "itemType": "command_execution", "toolUseId": "sub-1", "title": "Bash", "status": status, "agentId": "agent-a" });
        ThreadItem::from(owned("agent-a", tool(kind, payload, "t1")))
    };
    let chunk = tool("tool.output", json!({ "toolUseId": "sub-1", "streamKind": "command_output", "delta": "a.txt\n" }), "t1");
    let chunk = ThreadActivityItem { agent_id: chunk_agent_id.map(str::to_owned), ..chunk };
    let completed = call("tool.completed", "completed");
    vec![named(Role::User, "look around", "t1", "u1"), call("tool.started", "inProgress"), call("tool.updated", "inProgress"), chunk.into(), completed]
}
/// The one tool row of `agent-a`'s drill-in is the completion's.
fn assert_offers_the_completion(items: Vec<ThreadItem>) {
    let drill = transcript_entries(&of_items(items.clone()), drill("agent-a"));
    let tools = drill.entries.iter().filter(|e| e.kind == Kind::Tool);
    let rows: Vec<_> = tools.map(|e| (e.tool.as_ref().unwrap().status.as_str(), e.agent_id.as_deref(), e.output_item_id.clone())).collect();
    assert_eq!(rows, [("completed", Some("agent-a"), id_of(&items[4]))]);
}

/// "in a drill-in, a subagent's command with a streamed chunk offers its completion as outputItemId"
#[test]
fn a_subagents_streamed_command_offers_its_completion() {
    // The Claude adapter stamps a subagent's output with the agent, as every other row of the call.
    assert_offers_the_completion(subagent_call(Some("agent-a")));
}

/// "an older log's UNSTAMPED chunk of a subagent's call is that subagent's: its drill-in offers the completion"
#[test]
fn an_unstamped_chunk_takes_its_calls_owner() {
    // Claude used to write a subagent's Bash result with no agent id (fixture claude/07) while every other row of the call carried one.
    // The chunk takes its call's owner, as the GUI's drill-in reads it.
    let items = subagent_call(None);
    assert_offers_the_completion(items.clone());
    // Another agent's drill-in never takes it.
    assert_eq!(transcript_entries(&of_items(items), drill("agent-b")).entries, []);
}

/// "the parent view builds no entry from a chunk alone, stamped or not"
#[test]
fn the_parent_view_builds_no_entry_from_a_chunk() {
    // A subagent's chunk is its call's owner's, never a parent entry; and an older log's unstamped one still falls in the parent's scope
    // once the subagent's own rows are gone, where no owner can be read for it.
    let read = |items: Vec<ThreadItem>| of_kind(&transcript_entries(&of_items(items), whole()), Kind::Tool).is_some();
    for chunk_agent_id in [Some("agent-a"), None] {
        let items = subagent_call(chunk_agent_id);
        let alone = vec![items[0].clone(), items[3].clone()];
        assert!(!read(items), "{chunk_agent_id:?}");
        assert!(!read(alone), "{chunk_agent_id:?}: nor once the subagent's rows are gone");
    }
}

/// "a call whose rows are all turnless, ownerless and unclosed is no entry — what a rewind of the turn they preceded left"
#[test]
fn a_turnless_ownerless_unclosed_call_is_no_entry() {
    // A log written before 2026-09-28: a Claude parent call registered while no turn was open (the tail of an interrupted message, or,
    // before a woken parent's first message was held for its turn, any woken call) sent its start and an early input update out turnless,
    // and its rows from the next turn's opening on (the update that adopted it first) carry that turn, which a rewind removes, leaving
    // the turnless ones behind. The GUI hides them (the start superseded, the in-progress update a neutral row). The normaliser writes no
    // such rows any more.
    let call = |kind: &str, status: &str, turn_id: Option<&str>| {
        let payload = json!({ "itemType": "command_execution", "toolUseId": "call-1", "title": "Command run", "status": status, "data": { "command": "cat out.txt" } });
        ThreadItem::from(tool(kind, payload, turn_id))
    };
    let prompt = named(Role::User, "look around", "t1", "u1");
    let tools = |rows: &[&ThreadItem], agent_id: Option<&str>| -> Vec<TranscriptEntry> {
        let items = [&prompt].into_iter().chain(rows.iter().copied()).cloned().collect();
        transcript_entries(&of_items(items), TranscriptOptions { agent_id, ..whole() }).entries.into_iter().filter(|e| e.kind == Kind::Tool).collect()
    };
    let statuses = |rows: &[&ThreadItem]| tools(rows, None).into_iter().map(|e| e.tool.unwrap().status).collect::<Vec<_>>();
    let start = call("tool.started", "inProgress", None);
    let early = call("tool.updated", "inProgress", None);
    assert_eq!(tools(&[&start], None), [], "the start alone is no running call");
    assert_eq!(tools(&[&start, &early], None), [], "nor with its early input update");
    assert_eq!(tools(&[&early], None), [], "nor the update alone");
    // Such a log's adopted call while it ran (start, early update, the adopting update on the turn that opened) is the running call's
    // entry.
    let adopted = tools(&[&start, &early, &call("tool.updated", "inProgress", Some("t1"))], None);
    let rows: Vec<_> = adopted.iter().map(|e| e.tool.as_ref().unwrap()).map(|t| (t.status.as_str(), t.command.as_deref())).collect();
    assert_eq!(rows, [("inProgress", Some("cat out.txt"))]);
    // A row of the call that closes it makes it the call's entry too, as before.
    assert_eq!(statuses(&[&start, &early, &call("tool.completed", "completed", Some("t1"))]), ["completed"]);
    assert_eq!(statuses(&[&start, &call("tool.completed", "completed", None)]), ["completed"], "a close is enough");
    // A keyed start in a turn is a running call's entry, and so is a call with an owner: a subagent's call started while no parent turn
    // was open is turnless for its whole life.
    assert_eq!(statuses(&[&call("tool.started", "inProgress", Some("t1"))]), ["inProgress"]);
    let subagents = |kind: &str| {
        let payload = json!({ "itemType": "command_execution", "toolUseId": "call-2", "title": "Command run", "status": "inProgress", "agentId": "agent-a" });
        ThreadItem::from(owned("agent-a", tool(kind, payload, None)))
    };
    let owned = tools(&[&subagents("tool.started"), &subagents("tool.updated")], Some("agent-a"));
    let rows: Vec<_> = owned.iter().map(|e| (e.tool.as_ref().unwrap().status.as_str(), e.agent_id.as_deref())).collect();
    assert_eq!(rows, [("inProgress", Some("agent-a"))]);
}

/// "hooks: a failed completion is an error row, a cancelled one a warning row; starts, progress and successes are no row"
#[test]
fn hooks_are_rows_only_when_they_fail_or_are_cancelled() {
    let snap = of_items(vec![
        user("Format it.", "t1"),
        labelled("hook.started", json!({ "hookId": "h1", "hookName": "fmt", "hookEvent": "PostToolUse" }), Tone::Info, "Hook fmt started"),
        labelled("hook.progress", json!({ "hookId": "h1", "stdout": "formatting…" }), Tone::Info, "Hook progress"),
        labelled("hook.completed", json!({ "hookId": "h1", "outcome": "success" }), Tone::Info, "Hook completed"),
        labelled("hook.completed", json!({ "hookId": "h2", "outcome": "error", "stderr": "prettier: not found", "exitCode": 127 }), Tone::Error, "Hook failed"),
        labelled("hook.completed", json!({ "hookId": "h3", "outcome": "cancelled" }), Tone::Info, "Hook cancelled"),
        assistant("Formatted, but one hook failed.", "t1"),
    ]);
    assert_eq!(
        texts(&transcript_entries(&snap, whole())),
        [
            (Kind::User, Some("Format it.")),
            (Kind::Error, Some("Hook failed")),
            (Kind::Warning, Some("Hook cancelled")),
            (Kind::Assistant, Some("Formatted, but one hook failed.")),
        ]
    );
    let lean = transcript_entries(&snap, including(TOOLS));
    assert_eq!(kinds(&lean), [Kind::User, Kind::Assistant], "hook rows are activity rows: include \"activity\"");
}

fn phased(text: &str, turn_id: &str, kind: ThreadMessageKind) -> ThreadItem {
    ThreadMessageItem { message_kind: Some(kind), ..said(Role::Assistant, text, turn_id) }.into()
}

/// "a commentary message is an assistant row marked commentary: true; the turn's answer carries no such field"
#[test]
fn a_commentary_message_is_marked() {
    let snap = of_items(vec![
        user("Fix the parser.", "t1"),
        phased("I'll look at the failing test first.", "t1", ThreadMessageKind::Commentary),
        tool("tool.completed", json!({ "itemType": "command_execution", "toolUseId": "t", "title": "pnpm test", "status": "completed", "detail": "1 failed" }), "t1").into(),
        phased("Fixed: the parser skipped empty lines.", "t1", ThreadMessageKind::Answer),
        assistant("Anything else?", "t1"),
    ]);
    let r = transcript_entries(&snap, whole());
    let rows: Vec<_> = r.entries.iter().filter(|e| e.kind == Kind::Assistant).map(|e| (e.text.as_deref().unwrap(), e.commentary)).collect();
    assert_eq!(rows, [("I'll look at the failing test first.", Some(true)), ("Fixed: the parser skipped empty lines.", None), ("Anything else?", None)]);
}

/// "the spared commentary is the latest turn's LAST: an earlier one, a newer tool row and an older turn's answer all go before it"
#[test]
fn the_spared_commentary_is_the_latest_turns_last() {
    // Turn 1 answered; turn 2, the latest, narrated twice and was interrupted in a call, never answering.
    let first = format!("Two tests fail on empty lines. {}", "Reading the tokenizer. ".repeat(40));
    let last = format!("Fixing the tokenizer next. {}", "It drops a trailing newline. ".repeat(60)); // alone over the budget: cut to fit
    let items = vec![
        user("Why does the parser fail?", "t1"),
        assistant("It skips empty lines.", "t1"),
        user("Fix it.", "t2"),
        phased(&first, "t2", ThreadMessageKind::Commentary),
        tool("tool.completed", json!({ "itemType": "command_execution", "toolUseId": "p", "title": "pnpm test", "status": "completed", "command": "pnpm test", "detail": "2 failed" }), "t2").into(),
        phased(&last, "t2", ThreadMessageKind::Commentary),
        tool("tool.started", json!({ "itemType": "command_execution", "toolUseId": "l", "title": "pnpm lint", "status": "inProgress", "command": "pnpm lint" }), "t2").into(),
    ];
    let turns = vec![turn(), Turn { state: TurnState::Interrupted, ..turn_of("t2", 2, &items[2], items.last().unwrap()) }];
    let mut snap = ThreadSnapshotPayload { turns, ..of_items(items) };
    let r = transcript_entries(&snap, within(2_000));
    assert!(r.truncated && budget_size(&r) <= 2_000, "trimmed within the budget ({})", budget_size(&r));
    let rows: Vec<_> = r.entries.iter().map(|e| (e.turn, e.kind, e.commentary)).collect();
    assert_eq!(rows, [(Some(2), Kind::Assistant, Some(true))], "every other row goes, the newest one included");
    assert!(last.starts_with(head_of(r.entries[0].text.as_deref().unwrap())), "a head of the LAST narration");
    let answer = "The parser keeps empty lines.";
    snap.items.push(phased(answer, "t2", ThreadMessageKind::Answer));
    let answered = transcript_entries(&snap, within(2_000));
    assert!(texts(&answered).contains(&(Kind::Assistant, Some(answer))), "an answer takes priority over the commentary");
    assert!(!answered.entries.iter().any(|e| e.commentary.is_some()), "the commentary is shed before the answer");
}

/// "compaction rows follow the shared rule: no state is settled, the legacy marker counts, a subagent's own stays out of the parent view"
#[test]
fn compaction_rows_follow_the_shared_rule() {
    let items = vec![
        user("Keep going.", "t1"),
        // An old log's settled marker had no state at all.
        labelled("context-compaction", json!({ "beforeTokens": 9_000, "afterTokens": 900 }), Tone::Info, "Context compacted"),
        // An older log's spelling: thread.state.changed. Only "compacted" is a marker.
        labelled("thread.state.changed", json!({ "state": "compacted", "beforeTokens": 8_000, "afterTokens": 800 }), Tone::Info, "Context compacted"),
        labelled("thread.state.changed", json!({ "state": "running" }), Tone::Info, "Running"),
        labelled("context-compaction", json!({ "state": "compacting" }), Tone::Info, "Compacting context"),
        labelled("context-compaction", json!({ "state": "compaction-failed", "error": "too large" }), Tone::Error, "Context compaction failed"),
        // A subagent compacting its own context: named on the payload only, or on the row.
        labelled("context-compaction", json!({ "state": "compacted", "agentId": "sub-1" }), Tone::Info, "Context compacted"),
        owned("sub-1", ThreadActivityItem { summary: "Context compacted".into(), ..row("context-compaction", json!({ "state": "compacted" }), "t1") }).into(),
    ];
    let snap = with_roster(items, vec![listed("sub-1", RuntimeSubagentAgentKind::Agent, "Explore", Status::Running)]);
    let r = transcript_entries(&snap, whole());
    let rows: Vec<_> = r.entries.iter().filter(|e| e.kind == Kind::Compaction).map(|e| (e.state.as_deref().unwrap(), e.before_tokens, e.after_tokens)).collect();
    assert_eq!(
        rows,
        [("compacted", Some(9_000.0), Some(900.0)), ("compacted", Some(8_000.0), Some(800.0)), ("compacting", None, None), ("compaction-failed", None, None)]
    );
    assert_eq!(kinds(&r), [Kind::User, Kind::Compaction, Kind::Compaction, Kind::Compaction, Kind::Compaction], "no other row: the running state is not a marker");
    // The drill-in keeps its own agent's rows as before: those stamped with its id on the row, as the GUI's drill-in reads them.
    let sub = transcript_entries(&snap, drill("sub-1"));
    let rows: Vec<_> = sub.entries.iter().map(|e| (e.kind, e.state.as_deref(), e.agent_id.as_deref())).collect();
    assert_eq!(rows, [(Kind::Compaction, Some("compacted"), Some("sub-1"))]);
    let lean = transcript_entries(&snap, including(TOOLS));
    assert!(of_kind(&lean, Kind::Compaction).is_none(), "compaction rows are activity rows: include \"activity\"");
}

/// "goal rows read as the GUI's timeline shows them: each change a line of its own, labelled by its summary, in log order; the progress
/// tick is none"
#[test]
fn goal_rows_read_as_the_timeline_shows_them() {
    let goal = |over: Value| {
        let mut goal = json!({ "objective": "Make the build green", "status": "active" });
        rt::json::spread(goal.as_object_mut().unwrap(), &over);
        goal
    };
    let update = |payload: Value, summary: &str| labelled(GOAL_ACTIVITY_KIND, payload, Tone::Info, summary);
    let tick = ThreadActivityItem {
        id: "goal-progress:c1".into(),
        summary: "Goal progress".into(),
        ..row(GOAL_ACTIVITY_KIND, json!({ "goal": goal(json!({ "rounds": 2 })), "change": "progress" }), "t1")
    };
    let snap = of_items(vec![
        user("/goal Make the build green", "t1"),
        update(json!({ "goal": goal(json!({})), "change": "set" }), "Goal set: Make the build green"),
        // The goal's heartbeat: written under one stable id per thread and replaced in place, never a row.
        tick.into(),
        update(json!({ "goal": goal(json!({ "rounds": 2, "lastCheck": "2 tests still fail" })), "change": "checked" }), "Goal check 2: not met — 2 tests still fail"),
        update(json!({ "goal": goal(json!({ "status": "paused" })), "change": "paused" }), "Goal paused"),
        // The answer to a host-run `/goal status` (Codex).
        labelled(GOAL_STATUS_ACTIVITY_KIND, json!({}), Tone::Info, "Goal paused: Make the build green — 1,234 tokens, 1m"),
        update(json!({ "goal": goal(json!({})), "change": "resumed" }), "Goal resumed"),
        update(json!({ "goal": goal(json!({ "status": "complete", "rounds": 3 })), "change": "achieved" }), "Goal achieved: Make the build green"),
        update(json!({ "goal": null, "change": "cleared", "previous": goal(json!({ "status": "complete" })) }), "Goal cleared: Make the build green"),
        assistant("The build is green.", "t1"),
    ]);
    let r = transcript_entries(&snap, whole());
    assert_eq!(
        texts(&r),
        [
            (Kind::User, Some("/goal Make the build green")),
            (Kind::Info, Some("Goal set: Make the build green")),
            (Kind::Info, Some("Goal check 2: not met — 2 tests still fail")),
            (Kind::Info, Some("Goal paused")),
            (Kind::Info, Some("Goal paused: Make the build green — 1,234 tokens, 1m")),
            (Kind::Info, Some("Goal resumed")),
            (Kind::Info, Some("Goal achieved: Make the build green")),
            (Kind::Info, Some("Goal cleared: Make the build green")),
            (Kind::Assistant, Some("The build is green.")),
        ]
    );
    assert!(r.entries.iter().all(|e| e.turn == Some(1) && e.turn_id.as_deref() == Some("t1")), "numbered like every other row");
    let lean = transcript_entries(&snap, including(TOOLS));
    assert_eq!(kinds(&lean), [Kind::User, Kind::Assistant], "goal rows are activity rows: include \"activity\"");
}

/// "a goal that can't be met and a failed /goal command are error rows with the GUI's text; a goal row the GUI cannot read is still a
/// line of its own"
#[test]
fn failed_goals_are_error_rows_and_unreadable_ones_lines() {
    let previous = json!({ "objective": "Ship the API", "status": "failed", "lastCheck": "the upstream has no such endpoint" });
    let snap = of_items(vec![
        user("Keep going until the API ships.", "t1"),
        labelled(GOAL_ACTIVITY_KIND, json!({ "goal": null, "change": "failed", "previous": previous }), Tone::Error, "Goal can't be met: the upstream has no such endpoint"),
        labelled(GOAL_COMMAND_FAILED_ACTIVITY_KIND, json!({ "detail": "codex app-server is not running" }), Tone::Error, "Goal command failed"),
        // A newer host's change this reader does not know: the GUI shows it as its generic row, with its summary.
        labelled(GOAL_ACTIVITY_KIND, json!({ "goal": { "objective": "Ship the API", "status": "active" }, "change": "rescoped" }), Tone::Info, "Goal rescoped: Ship the API"),
        // Hidden only when it parses: a progress row the GUI cannot read is its generic row too.
        labelled(GOAL_ACTIVITY_KIND, json!({ "goal": { "status": "active" }, "change": "progress" }), Tone::Info, "Goal progress"),
    ]);
    assert_eq!(
        texts(&transcript_entries(&snap, whole())),
        [
            (Kind::User, Some("Keep going until the API ships.")),
            (Kind::Error, Some("Goal can't be met: the upstream has no such endpoint")),
            (Kind::Error, Some("Goal command failed: codex app-server is not running")),
            (Kind::Info, Some("Goal rescoped: Ship the API")),
            (Kind::Info, Some("Goal progress")),
        ]
    );
    let lean = transcript_entries(&snap, including(TOOLS));
    assert_eq!(kinds(&lean), [Kind::User], "error-toned goal rows are activity rows too");
}

// An old Claude log's re-emitted opening paragraph (spec §7.3): no row of the parent view, as the GUI leaves it out.

const OPENING: &str = "The subagent finished; merging its findings.";
const ANSWER: &str = "Merged: the parser now skips empty lines.";

/// A CLI-started turn as a host before the pre-turn-stream fix wrote it: its opening paragraph again at `result`, under a new id.
/// `agent_id` stamps every assistant message of it: a subagent's own turn.
fn re_emitted_turn(agent_id: Option<&str>) -> Vec<ThreadItem> {
    let spoke = |text: &str, id: &str| {
        ThreadItem::from(ThreadMessageItem { id: id.into(), agent_id: agent_id.map(str::to_owned), ..said(Role::Assistant, text, "t1") })
    };
    vec![
        user("go", "t1"),
        spoke(OPENING, "m-open"),
        tool("tool.completed", json!({ "itemType": "command_execution", "toolUseId": "tu1", "title": "Run pnpm check", "status": "completed" }), "t1").into(),
        spoke(ANSWER, "m-answer"),
        spoke(OPENING, "m-copy"),
    ]
}
fn assistant_texts(r: &TranscriptResult) -> Vec<&str> {
    r.entries.iter().filter(|e| e.kind == Kind::Assistant).filter_map(|e| e.text.as_deref()).collect()
}
const REPAIRED: [(Kind, Option<&str>); 4] =
    [(Kind::User, Some("go")), (Kind::Assistant, Some(OPENING)), (Kind::Tool, None), (Kind::Assistant, Some(ANSWER))];

/// "the parent view of a Claude thread has no row for a re-emitted opening paragraph: the first occurrence stays where it was said"
#[test]
fn a_re_emitted_opening_has_no_row_in_the_parent_view() {
    assert_eq!(texts(&transcript_entries(&of_items(re_emitted_turn(None)), whole())), REPAIRED);
    // So a shed spares the turn's real answer, never the copy: a budget for one row keeps the answer.
    let long = |text: &str| format!("{text} {}", "x".repeat(900));
    let tight = of_items(vec![
        user("go", "t1"),
        named(Role::Assistant, &long(OPENING), "t1", "l-open"),
        named(Role::Assistant, &long(ANSWER), "t1", "l-answer"),
        named(Role::Assistant, &long(OPENING), "t1", "l-copy"),
    ]);
    let shed = transcript_entries(&tight, within(2_000));
    assert!(shed.truncated && budget_size(&shed) <= 2_000, "trimmed within the budget ({})", budget_size(&shed));
    assert_eq!(assistant_texts(&shed), [long(ANSWER)]);
}

/// "a drill-in and a Codex thread keep every message: only a Claude thread's parent view drops a copy, as in the GUI"
#[test]
fn a_drill_in_and_a_codex_thread_keep_every_message() {
    // A subagent's own turn with the same shape: its drill-in shows its messages as they are, on a Claude thread too.
    let started = row("task.started", json!({ "taskId": "task-1", "title": "Explore", "agentKind": "agent", "status": "running" }), "t1");
    let items = [started.into()].into_iter().chain(re_emitted_turn(Some("task-1"))).collect();
    let sub = with_roster(items, vec![listed("task-1", RuntimeSubagentAgentKind::Agent, "Explore", Status::Completed)]);
    assert_eq!(assistant_texts(&transcript_entries(&sub, drill("task-1"))), [OPENING, ANSWER, OPENING]);
    assert!(assistant_texts(&transcript_entries(&sub, whole())).is_empty(), "the subagent's messages stay out of the parent view, as ever");
    // Only a Claude log holds such a copy: a Codex thread's repeat is its own words.
    let codex = ThreadSnapshotPayload { head: ThreadHead { adapter: AgentAdapterId::Codex, ref_id: "codex".into(), ..head() }, ..of_items(re_emitted_turn(None)) };
    assert_eq!(assistant_texts(&transcript_entries(&codex, whole())), [OPENING, ANSWER, OPENING]);
}

/// "a read with older pages merged under the window counts the copies over all of it: the opening a page brought back finds the copy"
#[test]
fn merged_pages_count_the_copies_over_all_of_it() {
    let merged = re_emitted_turn(None);
    // The window starts mid-turn, the opening evicted: it compares with its own first message, where the copy is none.
    let window = &merged[2..];
    assert_eq!(assistant_texts(&transcript_entries(&of_items(window.to_vec()), whole())), [ANSWER, OPENING]);
    // read_transcript's page merged under it holds the turn's start: now the copy is found, and has no row.
    let r = transcript_entries(&of_items(merged.clone()), TranscriptOptions { window_items: Some(window), ..whole() });
    assert_eq!(texts(&r), REPAIRED);
}

// Claude workflow runs: a coordinator and its members.

/// A workflow run's rows in one turn: the coordinator's launch, each member's launch and end, and member-owned work.
fn workflow_turn() -> Vec<ThreadItem> {
    let task = |kind: &str, task_id: &str, over: Value| {
        let mut payload = json!({ "taskId": task_id, "agentKind": "agent", "status": if kind == "task.completed" { "completed" } else { "running" } });
        rt::json::spread(payload.as_object_mut().unwrap(), &over);
        ThreadItem::from(row(kind, payload, "t1"))
    };
    let (one, two) = (format!("{WF}:wf:1"), format!("{WF}:wf:2"));
    vec![
        user("Audit the frame pipeline.", "t1"),
        task("task.started", WF, json!({ "taskType": "local_workflow", "workflowName": "frame-audit", "description": "Audit the frame pipeline" })),
        task("task.started", &one, json!({ "title": "analyze:fframes", "parentAgentId": WF })),
        task("task.started", &two, json!({ "title": "analyze:audio", "parentAgentId": WF })),
        owned(&two, tool("tool.completed", json!({ "itemType": "command_execution", "toolUseId": "tu-a", "title": "Read capture.wav", "status": "failed", "detail": "timeout" }), "t1")).into(),
        ThreadMessageItem { agent_id: Some(two.clone()), ..said(Role::Assistant, "The capture did not load.", "t1") }.into(),
        task("task.completed", &two, json!({ "status": "failed" })),
        owned(&one, tool("tool.completed", json!({ "itemType": "command_execution", "toolUseId": "tu-f", "title": "Read decoder.ts", "status": "completed" }), "t1")).into(),
        task("task.completed", &one, json!({})),
        assistant("The run is underway.", "t1"),
    ]
}

/// "a workflow run is one coordinator anchor in the parent view and excludes member-owned rows"
#[test]
fn a_workflow_run_is_one_coordinator_anchor() {
    let r = transcript_entries(&with_roster(workflow_turn(), workflow_roster()), TranscriptOptions { turns: 1, ..whole() });
    let anchors: Vec<_> = r.entries.iter().filter_map(|e| e.subagent.as_ref()).map(|s| (s.id.as_str(), s.title.as_deref(), s.status.as_str())).collect();
    assert_eq!(anchors, [(WF, Some("Audit the frame pipeline"), "running")], "the members' launches and ends fold into the run's anchor");
    assert!(!r.entries.iter().any(|e| e.agent_id.is_some()), "member-owned rows stay out of the parent view");
}

/// "members whose roster rows aged out still fold into their coordinator's anchor, by the id before their slot"
#[test]
fn aged_out_members_fold_by_the_id_before_their_slot() {
    let r = transcript_entries(&of_items(workflow_turn()), TranscriptOptions { turns: 1, ..whole() });
    assert_eq!(r.entries.iter().filter_map(|e| e.subagent.as_ref()).map(|s| s.id.as_str()).collect::<Vec<_>>(), [WF]);
}

/// "a 100-agent workflow over the budget sheds its members, never its coordinator or the direct subagents"
#[test]
fn a_hundred_agent_workflow_sheds_its_members() {
    let member = |i: i64| RuntimeSubagent {
        kind: RuntimeSubagentKind::WorkflowAgent,
        parent_agent_id: Some(WF.into()),
        agent_index: Some(i + 1),
        phase_index: Some(1),
        title: format!("analyze:{}: {}", i + 1, "compare the frame timestamps ".repeat(3)),
        status: if i < 90 { Status::Completed } else { Status::Running },
        first_seen_at: stamp(20 + i),
        ..roster_agent(&format!("{WF}:wf:{}", i + 1))
    };
    let members: Vec<Rc<RuntimeSubagent>> = (0..100).map(member).map(Rc::new).collect();
    let coordinator = RuntimeSubagent {
        kind: RuntimeSubagentKind::Workflow,
        agent_kind: RuntimeSubagentAgentKind::Background,
        title: "Audit".into(),
        status: Status::Running,
        workflow_name: Some("frame-audit".into()),
        phases: vec![TaskWorkflowPhase { index: 1, title: "Analyze".into(), origin: rt::Origin::new() }],
        first_seen_at: stamp(10),
        ..roster_agent(WF)
    };
    let direct = |id: &str, title: &str, status: Status, n: i64| Rc::new(RuntimeSubagent { title: title.into(), status, first_seen_at: stamp(n), ..roster_agent(id) });
    let mut roster = vec![direct("task-a", "Old survey", Status::Completed, 1), Rc::new(coordinator)];
    roster.extend(members.iter().cloned());
    roster.push(direct("task-b", "Live check", Status::Running, 200));
    let r = transcript_entries(&with_roster(one_turn(SURVEYED), roster), within(4_000));
    assert!(budget_size(&r) <= 4_000, "{} bytes", budget_size(&r));
    assert_eq!(r.subagents_truncated, Some(true));
    let kept = ids(&r);
    assert!(["task-a", WF, "task-b"].iter().all(|id| kept.contains(id)), "{}", kept.join(", "));
    assert_eq!(r.subagents.iter().find(|s| s.id == WF).unwrap().workflow.as_ref().unwrap().agents, 100);
    // Settled members went first, oldest first: every live member is left, with the newest settled ones the room allows.
    let kept_members: Vec<_> = r.subagents.iter().filter(|s| s.parent_agent_id.as_deref() == Some(WF)).collect();
    assert!(kept_members.len() < 100, "{} members kept", kept_members.len());
    assert_eq!(kept_members.iter().filter(|s| s.status == "running").count(), 10, "every live member kept");
    let expected: Vec<&str> = members[100 - kept_members.len()..].iter().map(|m| m.id.as_str()).collect();
    assert_eq!(kept_members.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), expected);
}
