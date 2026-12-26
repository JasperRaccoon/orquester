//! Port of packages/api/src/agent-chat/fold-snapshot.test.ts
//!
//! The fold snapshot (`state.json`, design 2026-09-23 "thread index and lazy boot", A2): a cached fold as of one `seq`, which a cold
//! load folds the log's tail on top of. These cases cover persisted-data fidelity, malformed cache rejection and explicit outcomes when
//! events follow a JSON restore.
use super::*;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ContinueAfterRestart, ThreadMessageRole};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::DomainEvent;
use orq_api_agent_chat_9::api_pkg::agent_chat::fold::{apply_domain_event, create_empty_thread_state, fold_thread};
use orq_api_agent_chat_9::api_pkg::agent_chat::test_helpers::{
    activity, activity_with_id, agent_task, appended, created, messages, reset, sent, turn_start,
};
use serde_json::json;

/// `ev(type, payload)` as a log line has it: the payload as JSON.
fn ev(kind: &str, payload: Value) -> DomainEvent {
    let mut event = rt::json::to_value(&turn_start("the envelope"));
    event["type"] = kind.into();
    event["payload"] = payload;
    rt::json::from_value(event).unwrap()
}

/// `ev("thread.activity-appended", { activity: activity(kind, payload, overrides) })`.
fn row(kind: &str, payload: Value, overrides: Value) -> DomainEvent {
    let mut row = rt::json::to_value(&activity(kind, payload));
    rt::json::spread(row.as_object_mut().unwrap(), &overrides);
    ev("thread.activity-appended", json!({ "activity": row }))
}

/// Two turns of a thread with every part of the fold populated: a prompt with attachments and chips, streamed reasoning and answer text,
/// a tool row updated in place, a subagent with its own rows and message, a background shell, a resolved approval (the tombstone), an
/// open approval, an async question, a compaction marker, a provider goal (goals §4.4), a settled turn with usage, a checkpoint, and a
/// second turn still streaming.
fn rich_log() -> Vec<DomainEvent> {
    reset();
    vec![
        created(),
        ev("thread.meta-updated", json!({ "title": "Snapshot me" })),
        ev(
            "thread.message-sent",
            json!({
                "messageId": "user:1",
                "role": "user",
                "text": "fix the bug",
                "streaming": false,
                "turnId": null,
                "attachments": [{ "type": "image", "id": "att-1", "name": "shot.png", "mimeType": "image/png", "sizeBytes": 1234 }],
                "context": [{ "kind": "file", "label": "src/a.ts", "ref": "/w/p/src/a.ts" }]
            }),
        ),
        ev(
            "thread.turn-start-requested",
            json!({ "turnId": null, "messageId": "user:1", "interactionMode": "default", "modelSelection": { "model": "opus" } }),
        ),
        ev(
            "thread.session-set",
            json!({ "session": {
                "status": "running",
                "activeTurnId": "T-1",
                "providerThreadId": "prov-1",
                "resumeCursor": { "resume": "prov-1", "turnCount": 0 }
            } }),
        ),
        ev(
            "thread.message-sent",
            json!({
                "messageId": "reasoning:1",
                "role": "reasoning",
                "text": "Think",
                "streaming": true,
                "turnId": "T-1",
                "reasoningKind": "summary"
            }),
        ),
        sent("reasoning:1", ThreadMessageRole::Reasoning, "ing…", true, Some("T-1")),
        ev(
            "thread.message-sent",
            json!({
                "messageId": "assistant:1",
                "role": "assistant",
                "text": "Looking",
                "streaming": true,
                "turnId": "T-1",
                "messageKind": "commentary"
            }),
        ),
        sent("assistant:1", ThreadMessageRole::Assistant, " at it.", true, Some("T-1")),
        sent("assistant:1", ThreadMessageRole::Assistant, "", false, Some("T-1")),
        row(
            "tool.started",
            json!({ "toolUseId": "tu-1", "title": "Read" }),
            json!({ "id": "tool:tu-1", "turnId": "T-1", "tone": "tool", "status": "inProgress" }),
        ),
        row(
            "tool.completed",
            json!({ "toolUseId": "tu-1", "title": "Read", "detail": "42 lines" }),
            json!({ "id": "tool:tu-1", "turnId": "T-1", "tone": "tool", "status": "completed" }),
        ),
        row(
            "task.started",
            agent_task("agent-1", json!({ "toolUseId": "toolu_agent", "title": "Reviewer", "description": "Review the diff" })),
            json!({ "id": "task:agent-1", "turnId": "T-1" }),
        ),
        row(
            "task.progress",
            agent_task("agent-1", json!({ "summary": "reading files", "usage": { "totalTokens": 1200, "toolUses": 3 } })),
            json!({ "id": "task-progress:agent-1", "turnId": "T-1" }),
        ),
        row(
            "tool.completed",
            json!({ "toolUseId": "tu-sub" }),
            json!({ "id": "tool:tu-sub", "turnId": "T-1", "agentId": "agent-1", "parentToolUseId": "toolu_agent" }),
        ),
        ev(
            "thread.message-sent",
            json!({
                "messageId": "assistant:1:agent-1",
                "role": "assistant",
                "text": "Sub says hi",
                "streaming": false,
                "turnId": "T-1",
                "agentId": "agent-1"
            }),
        ),
        row(
            "task.started",
            json!({ "taskId": "shell-1", "isBackgrounded": true, "description": "npm run dev" }),
            json!({ "id": "task:shell-1", "turnId": "T-1" }),
        ),
        row(
            "approval.requested",
            json!({ "requestId": "req-closed", "requestType": "command_execution_approval", "detail": "rm -rf build" }),
            json!({ "tone": "approval", "turnId": "T-1" }),
        ),
        row(
            "approval.resolved",
            json!({ "requestId": "req-closed", "decision": "accept" }),
            json!({ "tone": "approval", "turnId": "T-1" }),
        ),
        row(
            "approval.requested",
            json!({
                "requestId": "req-open",
                "requestKind": "file-change",
                "requestType": "file_change_approval",
                "detail": "/w/p/a.ts",
                "toolUseId": "tu-2",
                "options": [
                    { "decision": "accept", "label": "Yes" },
                    { "decision": "decline", "label": "No", "warning": "careful" }
                ]
            }),
            json!({ "tone": "approval", "turnId": "T-1" }),
        ),
        row(
            "user-input.requested",
            json!({
                "requestId": "q-1",
                "responseMode": "message",
                "questions": [{
                    "id": "Which one?",
                    "header": "Pick",
                    "question": "Which one?",
                    "options": [
                        { "label": "A", "description": "first" },
                        { "label": "B", "description": "second", "value": "b" }
                    ],
                    "allowCustomAnswer": true
                }]
            }),
            json!({ "turnId": "T-1" }),
        ),
        row(
            "context-compaction",
            json!({ "state": "compacted", "beforeTokens": 100_000, "afterTokens": 20_000 }),
            json!({ "id": "compaction-1", "turnId": "T-1" }),
        ),
        row(
            "goal.updated",
            json!({
                "goal": {
                    "objective": "Make CI green",
                    "status": "active",
                    "rounds": 1,
                    "lastCheck": "lint still fails",
                    "tokenBudget": null
                },
                "change": "checked"
            }),
            json!({ "id": "goal-1", "turnId": "T-1" }),
        ),
        ev(
            "thread.session-set",
            json!({
                "session": { "status": "ready", "activeTurnId": null },
                "turn": {
                    "turnId": "T-1",
                    "tokenUsage": {
                        "usageScope": "main_agent",
                        "usageStatus": "complete",
                        "inputTokens": 10,
                        "outputTokens": 20,
                        "hasSubagents": true
                    },
                    "totalCostUsd": 0.25
                }
            }),
        ),
        ev(
            "thread.turn-diff-completed",
            json!({
                "turnCount": 1,
                "turnId": "T-1",
                "ref": "refs/orquester/checkpoints/x/turn/1",
                "status": "ready",
                "files": [{ "path": "src/a.ts", "additions": 3, "deletions": 1 }],
                "assistantMessageId": "assistant:1",
                "completedAt": "2026-01-01T01:00:00.000Z"
            }),
        ),
        sent("user:2", ThreadMessageRole::User, "and the tests", false, None),
        ev("thread.turn-start-requested", json!({ "turnId": null, "messageId": "user:2", "interactionMode": "plan" })),
        ev("thread.session-set", json!({ "session": { "status": "running", "activeTurnId": "T-2" } })),
        ev(
            "thread.message-sent",
            json!({
                "messageId": "assistant:2",
                "role": "assistant",
                "text": "Running",
                "streaming": true,
                "turnId": "T-2",
                "messageKind": "answer"
            }),
        ),
    ]
}

/// A value written to a file and read back.
fn on_disk<T: Serialize>(value: &T) -> Value {
    rt::json::parse(&rt::json::stringify(value)).unwrap()
}

/// A plain JSON copy of the serialized form, to corrupt in the rejection tests.
fn serialized_copy(state: &ThreadFoldState) -> Value {
    on_disk(&serialize_fold_state(state))
}

/// Snapshot `state` the way the store does: serialize, write JSON, read JSON, deserialize.
fn through_disk(state: &ThreadFoldState) -> ThreadFoldState {
    deserialize_fold_state(serialized_copy(state)).expect("a fold state must survive its own snapshot")
}

/// `delete value[field]`.
fn remove(value: &mut Value, field: &str) {
    assert!(rt::json::delete(value.as_object_mut().unwrap(), field).is_some(), "no {field} to delete");
}

type Corruption = (&'static str, Box<dyn Fn(&mut Value)>);

/// A corruption that sets the value at `path` (a JSON pointer whose last field may be new).
fn set(label: &'static str, path: &'static str, value: Value) -> Corruption {
    (label, Box::new(move |file| *place(file, path) = value.clone()))
}

/// A corruption that deletes the value at `path`.
fn unset(label: &'static str, path: &'static str) -> Corruption {
    let (parent, field) = path.rsplit_once('/').unwrap();
    (label, Box::new(move |file| remove(file.pointer_mut(parent).unwrap(), field)))
}

fn place<'v>(value: &'v mut Value, path: &str) -> &'v mut Value {
    let (parent, field) = path.rsplit_once('/').unwrap();
    match value.pointer_mut(parent).expect(path) {
        Value::Array(list) => &mut list[field.parse::<usize>().unwrap()],
        record => &mut record[field],
    }
}

// --- round trip ------------------------------------------------------------

/// a streamed message after restore updates the message following a colliding activity id
#[test]
fn a_streamed_message_after_restore_updates_the_message_following_a_colliding_activity_id() {
    reset();
    let restored = through_disk(&fold_thread([
        created(),
        sent("dup", ThreadMessageRole::User, "m", false, None),
        appended(activity_with_id("tool.started", json!({ "toolUseId": "t" }), "dup")),
        sent("dup", ThreadMessageRole::Assistant, "x", true, None),
    ]));
    let next = apply_domain_event(restored, &sent("dup", ThreadMessageRole::Assistant, "y", true, None));
    let rows: Vec<_> = next
        .items
        .iter()
        .map(|item| match item {
            ThreadItem::Message(message) => (message.role.as_str(), message.text.as_str()),
            ThreadItem::Activity(row) => (item.kind(), row.id.as_str()),
        })
        .collect();
    assert_eq!(rows, [("user", "m"), ("activity", "dup"), ("assistant", "xy")]);
}

/// the empty state and a headless state round-trip
#[test]
fn the_empty_state_and_a_headless_state_round_trip() {
    let empty = create_empty_thread_state();
    assert_eq!(through_disk(&empty), empty);

    reset();
    // A log whose first line was lost: rows fold, but there is no head.
    let mut only = sent("m", ThreadMessageRole::User, "hi", false, None);
    only.base.seq = 5;
    let headless = fold_thread([only]);
    assert_eq!(headless.head, None);
    assert_eq!(headless.seq, 5);
    assert_eq!(through_disk(&headless), headless);
}

/// a state built before the tombstone stamps existed keeps closedRequestAt absent
#[test]
fn a_state_built_before_the_tombstone_stamps_existed_keeps_closed_request_at_absent() {
    let legacy = ThreadFoldState { closed_request_at: None, ..fold_thread(rich_log()) };
    let serialized = serialized_copy(&legacy);
    assert_eq!(serialized.get("closedRequestAt"), None);
    let restored = deserialize_fold_state(serialized).unwrap();
    assert_eq!(restored, legacy);
    assert_eq!(restored.closed_request_at, None);
}

/// a cached head preserves restart continuation and both goal markers, and older heads omit them
#[test]
fn a_cached_head_preserves_restart_continuation_and_both_goal_markers_and_older_heads_omit_them() {
    let state = fold_thread(rich_log());
    let continuation: ContinueAfterRestart =
        rt::json::from_value(json!({ "turnId": "T-2", "prepared": true, "markedAt": "2026-09-27T08:00:00.000Z" })).unwrap();
    let mut marked = state.clone();
    {
        let head = Rc::make_mut(marked.head.as_mut().unwrap());
        head.continue_after_restart = Some(continuation.clone());
        head.resume_goal_after_restart = true;
        head.goal_held_for_handover = true;
    }
    let restored = through_disk(&marked).head.unwrap();
    assert_eq!(restored.continue_after_restart, Some(continuation));
    assert!(restored.resume_goal_after_restart);
    assert!(restored.goal_held_for_handover);
    let older = through_disk(&state).head.unwrap();
    assert_eq!(older.continue_after_restart, None);
    assert!(!older.resume_goal_after_restart);
    assert!(!older.goal_held_for_handover);
}

// --- continued folding after restore ---------------------------------------

/// a restored snapshot preserves closed requests, streamed text and activity updates through a trim
#[test]
fn a_restored_snapshot_preserves_closed_requests_streamed_text_and_activity_updates_through_a_trim() {
    reset();
    let request = Rc::new(activity("approval.requested", json!({ "requestId": "old", "requestType": "command_execution_approval" })));
    let mut events = vec![
        created(),
        appended(request.clone()),
        appended(activity("approval.resolved", json!({ "requestId": "old", "decision": "accept" }))),
        sent("answer", ThreadMessageRole::Assistant, "a", true, None),
    ];
    let tool = |payload: Value, id: &str| appended(activity_with_id("tool.completed", payload, id));
    events.extend((0..548).map(|index| tool(json!({ "toolUseId": format!("t{index}") }), &format!("row-{index}"))));
    let restored = [
        tool(json!({ "toolUseId": "t200", "status": "failed" }), "row-200"),
        tool(json!({ "toolUseId": "t548" }), "row-548"),
        sent("answer", ThreadMessageRole::Assistant, "b", true, None),
        sent("answer", ThreadMessageRole::Assistant, "", false, None),
        appended(request),
    ]
    .iter()
    .fold(through_disk(&fold_thread(events)), apply_domain_event);
    assert_eq!(restored.activities[0].id, "row-49");
    assert_eq!(restored.activities.len(), 501);
    let updated: Vec<_> = restored.activities.iter().filter(|row| row.id == "row-200").map(|row| row.payload.clone()).collect();
    assert_eq!(updated, [json!({ "toolUseId": "t200", "status": "failed" })]);
    let sent: Vec<_> = messages(&restored.items).iter().map(|item| (item.id.as_str(), item.text.as_str(), item.streaming)).collect();
    assert_eq!(sent, [("answer", "ab", false)]);
    assert_eq!(restored.pending.approvals, []);
    assert!(restored.evicted.unwrap().activities);
}

// --- deserialize_fold_state never trusts the file ------------------------------

/// anything that is not a serialized fold state deserializes to null
#[test]
fn anything_that_is_not_a_serialized_fold_state_deserializes_to_null() {
    for value in [json!(null), json!(42), json!("state"), json!([]), json!(true)] {
        assert_eq!(deserialize_fold_state(value.clone()), None, "expected None for {value}");
    }
}

/// an approval answered before the snapshot is still answered after it
#[test]
fn an_approval_answered_before_the_snapshot_is_still_answered_after_it() {
    let answered = |id: &str, at: &str| Some(Rc::new(IndexMap::from([(id.to_owned(), at.to_owned())])));
    let state = ThreadFoldState {
        answered_approvals: answered("r1", "2026-01-01T00:00:09.000Z"),
        answered_questions: answered("q1", "2026-01-01T00:00:10.000Z"),
        ..fold_thread(rich_log())
    };
    let restored = through_disk(&state);
    assert_eq!(restored.answered_approvals, answered("r1", "2026-01-01T00:00:09.000Z"));
    assert_eq!(restored.answered_questions, answered("q1", "2026-01-01T00:00:10.000Z"));
    let older = ThreadFoldState { answered_approvals: None, ..state };
    assert_eq!(serialized_copy(&older).get("answeredApprovals"), None, "absent stays absent");
}

/// a missing top-level field is rejected; only closedRequestAt is optional
#[test]
fn a_missing_top_level_field_is_rejected_only_closed_request_at_is_optional() {
    let state = fold_thread(rich_log());
    for key in
        ["head", "items", "turns", "checkpoints", "pending", "roster", "goal", "closedRequestIds", "closedRequestAt", "seq", "deleted"]
    {
        let mut copy = serialized_copy(&state);
        remove(&mut copy, key);
        let restored = deserialize_fold_state(copy);
        if key == "closedRequestAt" {
            assert!(restored.is_some(), "closedRequestAt may be absent");
        } else {
            assert_eq!(restored, None, "missing {key} must be rejected");
        }
    }
}

/// a field of the wrong shape anywhere in the state is rejected
#[test]
fn a_field_of_the_wrong_shape_anywhere_in_the_state_is_rejected() {
    let state = fold_thread(rich_log());
    // The first message is the first item; the first activity is where the paths below say.
    assert_eq!(state.items.iter().position(|item| item.kind() == "message"), Some(0));
    assert_eq!(state.items.iter().position(|item| item.kind() == "activity"), Some(3));
    let corruptions = [
        set("items is not an array", "/items", json!({})),
        set("an item of an unknown kind", "/items/0/kind", json!("note")),
        unset("a message without text", "/items/0/text"),
        set("a message whose streaming flag is not a boolean", "/items/0/streaming", json!("yes")),
        set("a message whose attachments are not a list", "/items/0/attachments", json!("shot.png")),
        unset("an activity without a summary", "/items/3/summary"),
        unset("an activity without a turnId", "/items/3/turnId"),
        set("a turn whose state is not a string", "/turns/0/state", json!(7)),
        unset("a turn without a turnId", "/turns/0/turnId"),
        set("a turn whose usage is not a record", "/turns/0/tokenUsage", json!(12)),
        set("checkpoint files that are not a list", "/checkpoints/0/files", json!("none")),
        set("a checkpoint file count that is a string", "/checkpoints/0/files/0/additions", json!("3")),
        set("pending approvals that are not a list", "/pending/approvals", json!(null)),
        set("a question whose options are not a list", "/pending/userInputs/0/questions/0/options", json!({})),
        unset("a pending question without dismissible", "/pending/userInputs/0/dismissible"),
        set("a roster row without a status", "/roster/0/status", json!(null)),
        set("a roster row whose recent activity is not a list", "/roster/0/recentActivity", json!("x")),
        unset("a roster row whose usage has no total", "/roster/0/usage/totalTokens"),
        set("a non-string tombstone", "/closedRequestIds", json!(["a", 1])),
        set("a tombstone stamp that is not a pair", "/closedRequestAt", json!([["a"]])),
        set("tombstone stamps that are not a list", "/closedRequestAt", json!({})),
        set("an answered approval that is not a pair", "/answeredApprovals", json!([["r1"]])),
        set("an answered question that is not a pair", "/answeredQuestions", json!([[1, "x"]])),
        set("a negative seq", "/seq", json!(-1)),
        set("a fractional seq", "/seq", json!(1.5)),
        ("a string seq", Box::new(|copy| copy["seq"] = copy["seq"].to_string().into())),
        set("a deleted flag that is not a boolean", "/deleted", json!("no")),
        unset("a head without a session", "/head/session"),
        unset("a session without activeTurnId", "/head/session/activeTurnId"),
        set("a model selection without a model", "/head/modelSelection/model", json!(1)),
        set("a malformed continuation marker", "/head/continueAfterRestart", json!({ "prepared": true })),
        set("a continuation stamp that is not a string", "/head/continueAfterRestart", json!({ "turnId": "T-2", "markedAt": 7 })),
        set("a goal-resume marker that is not `true`", "/head/resumeGoalAfterRestart", json!(false)),
        set("a goal-hold marker that is not `true`", "/head/goalHeldForHandover", json!("yes")),
        ("a head folded to another seq than the state", Box::new(|copy| copy["head"]["seq"] = (copy["seq"].as_i64().unwrap() + 1).into())),
    ];
    for (label, corrupt) in corruptions {
        let mut copy = serialized_copy(&state);
        corrupt(&mut copy);
        assert_eq!(deserialize_fold_state(copy), None, "{label}");
    }
}

/// a question option's preview is lenient: absent loads, malformed is dropped, valid rides through
#[test]
fn a_question_option_s_preview_is_lenient_absent_loads_malformed_is_dropped_valid_rides_through() {
    const OPTIONS: &str = "/pending/userInputs/0/questions/0/options";
    let state = fold_thread(rich_log());
    let old = serialized_copy(&state);
    // `{ ...options()[index], ...extra }`.
    let option = |index: usize, extra: Value| {
        let mut option = old.pointer(OPTIONS).unwrap()[index].clone();
        rt::json::spread(option.as_object_mut().unwrap(), &extra);
        option
    };
    let with_options = |options: Value| {
        let mut copy = old.clone();
        *place(&mut copy, OPTIONS) = options;
        deserialize_fold_state(copy)
    };
    let options_of = |restored: ThreadFoldState| on_disk(&restored.pending.user_inputs[0].questions[0].options);

    // A snapshot written before previews existed: no option carries one.
    assert_eq!(option(0, json!({})).get("preview"), None);
    assert!(deserialize_fold_state(old.clone()).is_some());

    let valid = json!([
        option(0, json!({ "preview": "```ts\nconst a = 1;\n```", "previewFormat": "markdown" })),
        option(1, json!({ "preview": "<b>B</b>", "previewFormat": "html" }))
    ]);
    assert_eq!(options_of(with_options(valid.clone()).unwrap()), valid);

    let malformed = json!([
        option(0, json!({ "preview": { "format": "svg", "body": "<svg/>" }, "previewFormat": "html" })),
        option(1, json!({ "preview": "kept", "previewFormat": "svg" })),
        { "label": "C", "description": "", "previewFormat": "markdown" }
    ]);
    let restored = with_options(malformed).expect("a bad preview never discards the snapshot");
    assert_eq!(
        options_of(restored),
        json!([
            // The preview and its format are dropped, the option stays.
            { "label": "A", "description": "first" },
            { "label": "B", "description": "second", "value": "b", "preview": "kept" },
            // A format without a preview is dropped.
            { "label": "C", "description": "" }
        ])
    );

    // The option's own fields are still strict.
    assert_eq!(with_options(json!([option(0, json!({ "label": 7 })), option(1, json!({}))])), None);
}

/// what the fold copies through untouched is not second-guessed
#[test]
fn what_the_fold_copies_through_untouched_is_not_second_guessed() {
    let state = fold_thread(rich_log());
    let activity_at = state.items.iter().position(|item| item.kind() == "activity").unwrap();
    let mut copy = serialized_copy(&state);
    // An activity payload and a resume cursor are provider-shaped: any JSON.
    copy["items"][activity_at]["payload"] = json!("a plain string payload");
    copy["head"]["session"]["resumeCursor"] = json!(["opaque", 1]);
    // A field this build does not know (a newer build's additive field) is carried.
    copy["items"][activity_at]["addedLater"] = json!({ "flag": true });
    let restored = deserialize_fold_state(copy.clone()).unwrap();
    assert_eq!(restored.items[activity_at].as_activity().unwrap().payload, json!("a plain string payload"));
    assert_eq!(restored.head.as_ref().unwrap().session.resume_cursor, Some(json!(["opaque", 1])));
    assert_eq!(
        serialized_copy(&restored)["items"][activity_at]["addedLater"],
        json!({ "flag": true }),
        "an additive field a newer build wrote rides through"
    );
}

// --- parse_fold_snapshot_file -------------------------------------------------------

const THREAD_ID: &str = "thread-1";

fn snapshot_file(state: &ThreadFoldState) -> FoldSnapshotFile {
    FoldSnapshotFile {
        version: FOLD_SNAPSHOT_VERSION,
        thread_id: THREAD_ID.into(),
        seq: state.seq,
        log_bytes: 48_213,
        written_at: "2026-09-23T12:00:00.000Z".into(),
        state: serialize_fold_state(state),
        extras: None,
    }
}

/// a well-formed snapshot file parses, and its state restores the fold
#[test]
fn a_well_formed_snapshot_file_parses_and_its_state_restores_the_fold() {
    let state = fold_thread(rich_log());
    let extras = json!({ "revertedTo": 2, "titleManual": true });
    let file = FoldSnapshotFile { extras: extras.as_object().cloned(), ..snapshot_file(&state) };
    let parsed = parse_fold_snapshot_file(on_disk(&file), THREAD_ID).unwrap();
    assert_eq!(parsed.version, FOLD_SNAPSHOT_VERSION);
    assert_eq!(parsed.thread_id, THREAD_ID);
    assert_eq!(parsed.seq, state.seq);
    assert_eq!(parsed.log_bytes, 48_213);
    assert_eq!(parsed.written_at, "2026-09-23T12:00:00.000Z");
    assert_eq!(parsed.extras.as_ref(), extras.as_object());
    let restored = restore_fold_state(&parsed.state).unwrap();
    assert_eq!(restored, state);
    // The two lists hold the same rows, which the fold's in-place updates and its retention go by.
    let rows: Vec<_> = restored.items.iter().filter_map(ThreadItem::as_activity).collect();
    assert_eq!(rows.len(), restored.activities.len());
    assert!(rows.iter().zip(restored.activities.iter()).all(|(item, row)| Rc::ptr_eq(item, row)));
}

/// a snapshot file of another version, another thread or a bad shape is rejected
#[test]
fn a_snapshot_file_of_another_version_another_thread_or_a_bad_shape_is_rejected() {
    let state = fold_thread(rich_log());
    let good = on_disk(&snapshot_file(&state));
    let rejects = [
        set("version 2 lost legacy compaction markers", "/version", json!(2)),
        set("version 3 lost running-call openings", "/version", json!(3)),
        set("version 4 has incompatible goal/open-work folds", "/version", json!(4)),
        set("a newer version", "/version", json!(FOLD_SNAPSHOT_VERSION + 1)),
        set("a version spelled as a string", "/version", json!(FOLD_SNAPSHOT_VERSION.to_string())),
        unset("no version", "/version"),
        set("another thread's file", "/threadId", json!("thread-2")),
        set("a negative seq", "/seq", json!(-1)),
        set("a fractional logBytes", "/logBytes", json!(10.5)),
        set("a string logBytes", "/logBytes", json!("10")),
        unset("no writtenAt", "/writtenAt"),
        set("extras that are a list", "/extras", json!(["revertedTo"])),
        set("extras that are a string", "/extras", json!("none")),
        ("a state that is not a fold state", Box::new(|file| file["state"] = json!({ "seq": file["seq"] }))),
        ("a file seq that disagrees with its state", Box::new(|file| file["seq"] = (file["seq"].as_i64().unwrap() - 1).into())),
        set("another thread's state under this thread's name", "/state/head/id", json!("thread-2")),
    ];
    for (label, corrupt) in rejects {
        let mut file = good.clone();
        corrupt(&mut file);
        assert_eq!(parse_fold_snapshot_file(file, THREAD_ID), None, "{label}");
    }
    for value in [json!(null), json!(42), json!("state.json"), json!([])] {
        assert_eq!(parse_fold_snapshot_file(value, THREAD_ID), None);
    }
    assert!(parse_fold_snapshot_file(good, THREAD_ID).is_some(), "the untouched file still parses");
}

/// a snapshot of an empty, headless fold is a valid file
#[test]
fn a_snapshot_of_an_empty_headless_fold_is_a_valid_file() {
    let empty = create_empty_thread_state();
    let file = FoldSnapshotFile { log_bytes: 0, ..snapshot_file(&empty) };
    let parsed = parse_fold_snapshot_file(on_disk(&file), THREAD_ID).unwrap();
    assert_eq!(restore_fold_state(&parsed.state), Some(empty));
}

// --- the goal (goals §4.4) -------------------------------------------------------
//
// The goal is the provider's state, derived by the fold; a stored goal the fold could not have written is doubt, and doubt is a cache miss:
// the host refolds from `events.ndjson` (AGENTS.md, "the fold snapshot and the thread index are caches, never authorities").

/// goal: null is a thread with no goal — accepted, and written for every state that has none
#[test]
fn goal_null_is_a_thread_with_no_goal_accepted_and_written_for_every_state_that_has_none() {
    reset();
    let none = fold_thread([created()]);
    assert_eq!(none.goal, Some(None));
    assert_eq!(serialized_copy(&none)["goal"], Value::Null);
    assert_eq!(through_disk(&none).goal, Some(None));
    assert!(parse_fold_snapshot_file(on_disk(&snapshot_file(&none)), THREAD_ID).is_some());

    // A state built before goals has no field at all: the file still says null, so every file this build writes carries the key.
    let legacy = ThreadFoldState { goal: None, ..fold_thread(rich_log()) };
    assert_eq!(serialized_copy(&legacy).get("goal"), Some(&Value::Null));
    assert_eq!(through_disk(&legacy).goal, Some(None));
}

/// a stored goal that is neither null nor a valid ThreadGoal rejects the snapshot: a cache miss
#[test]
fn a_stored_goal_that_is_neither_null_nor_a_valid_thread_goal_rejects_the_snapshot_a_cache_miss() {
    let state = fold_thread(rich_log());
    assert!(state.goal.as_ref().unwrap().is_some());
    let corruptions = [
        set("an unknown status", "/goal/status", json!("done")),
        set("a provider's own status spelling", "/goal/status", json!("budgetLimited")),
        set("an empty objective", "/goal/objective", json!("")),
        set("a numeric objective", "/goal/objective", json!(5)),
        unset("no objective", "/goal/objective"),
        unset("no updatedAt", "/goal/updatedAt"),
        set("a numeric updatedAt", "/goal/updatedAt", json!(5)),
        // Values the fold's parser drops: a goal the fold never writes.
        set("a negative round count", "/goal/rounds", json!(-1)),
        set("a round count spelled as a string", "/goal/rounds", json!("1")),
        set("a budget spelled as a string", "/goal/tokenBudget", json!("100")),
        set("an empty last check", "/goal/lastCheck", json!("")),
        set("a field the goal does not have", "/goal/verdict", json!("achieved")),
        set("a string", "/goal", json!("Make CI green")),
        set("a number", "/goal", json!(5)),
        set("a boolean", "/goal", json!(true)),
        set("a list", "/goal", json!([])),
        set("an empty record", "/goal", json!({})),
        set("a stamp alone", "/goal", json!({ "updatedAt": "2026-09-24T00:00:00.000Z" })),
    ];
    for (label, corrupt) in corruptions {
        let mut copy = serialized_copy(&state);
        corrupt(&mut copy);
        assert_eq!(deserialize_fold_state(copy), None, "{label}");
    }
}

/// a user message's own interaction mode is folded and survives the snapshot (T6-M2)
#[test]
fn a_user_message_s_own_interaction_mode_is_folded_and_survives_the_snapshot_t6_m2() {
    reset();
    let state = fold_thread([
        created(),
        ev(
            "thread.message-sent",
            json!({
                "messageId": "u1",
                "role": "user",
                "text": "plan this",
                "streaming": false,
                "turnId": "t1",
                "interactionMode": "plan"
            }),
        ),
    ]);
    assert_eq!(on_disk(&state.items)[0]["interactionMode"], "plan");
    assert_eq!(through_disk(&state), state);
}
