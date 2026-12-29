//! Port of apps/daemon/src/mcp/views.test.ts
use super::{
    SessionDetail, SessionReason, SessionView, ViewContext, chat_detail, pending_approval_views, pending_question_views, session_detail, session_view,
};
use crate::mcp::reads::find_session;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{RegistryKind, SessionActivity, SessionActivityState, SessionStatus, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, AgentAdapterId, AgentChatGoalSummary, AgentGoalStatus, PendingRequests, RuntimeSubagent, RuntimeSubagentStatus,
    ThreadActivityItem, ThreadActivityTone, ThreadGoal, ThreadHead, ThreadItem, ThreadMessageItem, ThreadMessageKind, ThreadMessageRole,
    ThreadSessionStatus, ThreadSnapshotPayload, Turn, TurnState,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures::{WF, activity, chat_summary, head, message, roster_agent, shell_summary, snapshot, stamp, turn, workflow_roster};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use rt::json::{stringify, to_value};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::rc::Rc;

const USER: ThreadMessageRole = ThreadMessageRole::User;
const ASSISTANT: ThreadMessageRole = ThreadMessageRole::Assistant;
/// Every status a goal has besides the two that can continue.
const STOPPED: [AgentGoalStatus; 5] =
    [AgentGoalStatus::Blocked, AgentGoalStatus::BudgetLimited, AgentGoalStatus::UsageLimited, AgentGoalStatus::Complete, AgentGoalStatus::Failed];

/// The bytes of `{"session": value}`.
fn session_bytes(value: &impl Serialize) -> usize {
    stringify(value).len() + r#"{"session":}"#.len()
}

fn code_points(text: &str) -> usize {
    text.chars().count()
}

fn capabilities(adapter: &str, value: Value) -> IndexMap<String, Map<String, Value>> {
    [(adapter.to_owned(), value.as_object().unwrap().clone())].into()
}

fn ctx() -> ViewContext {
    ViewContext {
        workspaces_dir: "/w".into(),
        adapter_by_ref_id: [("claude".to_owned(), AgentAdapterId::Claude), ("codex".to_owned(), AgentAdapterId::Codex)].into(),
        account_label_by_id: [("acc-1".to_owned(), "jasperclaude".to_owned())].into(),
        capabilities_by_adapter: capabilities(
            "claude",
            json!({ "sessionModelSwitch": "in-session", "supportsConversationRollback": true, "showPlanModeToggle": true, "reportsContextWindow": true,
                "compaction": { "type": "slash-command", "command": "/compact" }, "supportsBackgroundTasks": true, "supportsTaskStop": true }),
        ),
        profile_name_by_id: IndexMap::new(),
    }
}

fn summary(change: impl FnOnce(&mut SessionSummary)) -> SessionSummary {
    let mut s = chat_summary();
    change(&mut s);
    s
}

/// `chatSummary({ goal: { objective, status, continuing } })`.
fn with_goal(objective: &str, status: AgentGoalStatus, continuing: bool) -> SessionSummary {
    summary(|s| s.chat.goal = Some(Some(AgentChatGoalSummary { objective: objective.into(), status, continuing })))
}

/// [`with_goal`] of a Codex chat migrating the parser.
fn codex_goal(status: AgentGoalStatus, continuing: bool) -> SessionSummary {
    SessionSummary { ref_id: "codex".into(), ..with_goal("Migrate the parser", status, continuing) }
}

fn said(role: ThreadMessageRole, text: &str) -> ThreadItem {
    message(role, text).into()
}

fn commentary(text: &str) -> ThreadItem {
    ThreadMessageItem { message_kind: Some(ThreadMessageKind::Commentary), ..message(ASSISTANT, text) }.into()
}

fn row(kind: &str, payload: Value) -> ThreadItem {
    activity(kind, payload).into()
}

fn approval_row(payload: Value) -> ThreadItem {
    ThreadActivityItem { tone: ThreadActivityTone::Approval, ..activity("approval.requested", payload) }.into()
}

fn plan_row(id: &str, markdown: &str) -> ThreadItem {
    row("turn.proposed.completed", json!({ "planId": id, "planMarkdown": markdown }))
}

fn items(items: Vec<ThreadItem>) -> ThreadSnapshotPayload {
    ThreadSnapshotPayload { items, ..snapshot() }
}

fn pending(value: Value) -> PendingRequests {
    rt::json::from_value(value).unwrap()
}

fn codex_head() -> ThreadHead {
    ThreadHead { adapter: AgentAdapterId::Codex, ref_id: "codex".into(), ..head() }
}

fn thread_goal(value: Value) -> Option<Option<ThreadGoal>> {
    Some(Some(rt::json::from_value(value).unwrap()))
}

fn view(s: &SessionSummary) -> SessionView {
    session_view(s, &ctx())
}

fn detail(s: &SessionSummary, snap: &ThreadSnapshotPayload) -> SessionDetail {
    session_detail(s, snap, &ctx())
}

/// `chat.goal` of a list row, as JSON.
fn listed_goal(s: &SessionSummary) -> Value {
    to_value(&view(s).chat.unwrap().goal)
}

fn reply_text(snap: &ThreadSnapshotPayload) -> String {
    detail(&chat_summary(), snap).last_reply.unwrap().text
}

fn context_window(payloads: &[Value]) -> Value {
    let rows = payloads.iter().map(|payload| row("context-window.updated", payload.clone())).collect();
    to_value(&detail(&chat_summary(), &items(rows)).chat.context_window)
}

/// session views distinguish a new chat from running and exited terminals
#[test]
fn a_new_chat_and_running_and_exited_terminals_differ() {
    let new = summary(|s| {
        s.chat.chat_session_status = Some(ThreadSessionStatus::Idle);
        s.chat.latest_turn = Some(None);
    });
    assert_eq!(view(&new).reason, Some(SessionReason::New));
    assert_eq!(view(&SessionSummary { status: SessionStatus::Exited, exit_code: Some(0), ..shell_summary() }).reason, Some(SessionReason::Exited));
    assert_eq!(view(&shell_summary()).reason, None);
}

/// sessionView projects a chat summary and a terminal summary
#[test]
fn session_view_projects_a_chat_and_a_terminal() {
    assert_eq!(view(&chat_summary()).chat.unwrap().profile, None);
    let chat = to_value(&view(&SessionSummary { account_id: Some("acc-1".into()), ..chat_summary() }));
    assert_eq!((&chat["kind"], &chat["adapter"], &chat["agent"]), (&json!("chat"), &json!("claude"), &json!("claude")));
    assert_eq!(chat["project"], json!({ "workspace": "acme", "name": "api", "path": "/w/acme/api" }));
    assert_eq!((&chat["status"], &chat["attention"]), (&json!("idle"), &json!("finished")));
    assert_eq!((&chat["needsAttentionAt"], &chat["reason"]), (&json!(stamp(1)), &json!("completed")));
    assert_eq!(
        chat["chat"],
        json!({ "sessionStatus": "ready", "accountId": "acc-1", "profile": null,
            "latestTurn": { "turnId": "t1", "state": "completed", "startedAt": stamp(0), "completedAt": stamp(1) },
            "pending": { "approvals": false, "questions": false }, "planReady": false, "backgroundLiveness": null, "goal": null })
    );
    assert_eq!(chat.get("terminal"), None);
    assert_eq!(view(&chat_summary()).chat.unwrap().account_id, "system");
    // Agent Profiles: a chat's profile by id and name; one the daemon no longer lists by id alone; null and absent = Global.
    let named = ViewContext { profile_name_by_id: [("prof-1".to_owned(), "Video".to_owned())].into(), ..ctx() };
    let profile = |id: Option<&str>| {
        let s = SessionSummary { profile_id: Some(id.map(str::to_owned)), ..chat_summary() };
        to_value(&session_view(&s, &named).chat.unwrap().profile)
    };
    assert_eq!(profile(Some("prof-1")), json!({ "id": "prof-1", "name": "Video" }));
    assert_eq!(profile(Some("prof-gone")), json!({ "id": "prof-gone" }));
    assert_eq!(profile(None), Value::Null);
    let term = view(&SessionSummary { kind: RegistryKind::Agent, status: SessionStatus::Exited, exit_code: Some(1), ..shell_summary() });
    let term = to_value(&term);
    assert_eq!(term["kind"], "terminal");
    assert_eq!(term["terminal"], json!({ "status": "exited", "exitCode": 1, "legacyAgent": true }));
    assert_eq!(term.get("chat"), None);
}

/// sessionDetail merges the head, context window, pending requests, plan, roster and last reply
#[test]
fn session_detail_merges_the_snapshot() {
    let mut thread_head = ThreadHead { account_id: "acc-1".into(), home: AccountHomeKind::Account, turn_count: 2, ..head() };
    thread_head.session.last_error = Some("boom".into());
    thread_head.continue_after_restart = Some(rt::json::from_value(json!({ "turnId": "t1" })).unwrap());
    let of = |role, text: &str, turn: &str| -> ThreadItem { ThreadMessageItem { turn_id: Some(turn.into()), ..message(role, text) }.into() };
    let sub: ThreadItem = ThreadMessageItem { turn_id: Some("t2".into()), agent_id: Some("task-9".into()), ..message(ASSISTANT, "sub text") }.into();
    let question = json!({ "id": "Which db?", "header": "DB", "question": "Which db?", "options": [{ "label": "Postgres", "description": "pg" }] });
    let with = |extra: Value| {
        let mut question = question.clone();
        rt::json::spread(question.as_object_mut().unwrap(), &extra);
        question
    };
    let snap = ThreadSnapshotPayload {
        head: thread_head,
        turns: vec![
            turn(),
            Turn {
                turn_id: Some("t2".into()),
                turn_count: Some(2),
                requested_at: stamp(2),
                started_at: Some(stamp(2)),
                completed_at: Some(stamp(3)),
                ..turn()
            },
        ],
        items: vec![
            of(USER, "hi", "t1"),
            of(ASSISTANT, "first", "t1"),
            of(USER, "again", "t2"),
            of(ASSISTANT, "part one", "t2"),
            sub,
            of(ASSISTANT, "part two", "t2"),
            row("context-window.updated", json!({ "usedTokens": 50_000, "maxTokens": 200_000, "compactsAutomatically": true })),
            approval_row(json!({ "requestId": "r1", "requestKind": "command", "requestType": "command_execution_approval", "dismissible": false,
                "detail": "rm -rf build", "args": { "toolName": "Bash", "input": { "command": "rm -rf build" } } })),
            row("user-input.requested", json!({ "requestId": "q1", "dismissible": false, "questions": [with(json!({ "isSecret": true }))] })),
            plan_row("p1", "# Plan\n\ndo x"),
        ],
        pending: pending(json!({
            "approvals": [{ "requestId": "r1", "requestKind": "command", "createdAt": stamp(5), "detail": "rm -rf build" }],
            "userInputs": [{ "requestId": "q1", "createdAt": stamp(6), "dismissible": false, "turnId": "t2",
                "questions": [with(json!({ "multiSelect": false, "allowCustomAnswer": true }))] }]
        })),
        roster: vec![Rc::new(RuntimeSubagent {
            title: "Explore".into(),
            last_tool_name: Some("Read".into()),
            attempt: Some(1),
            first_seen_at: stamp(2),
            started_at: Some(stamp(2)),
            completed_at: Some(stamp(3)),
            updated_at: stamp(3),
            ..roster_agent("task-9")
        })],
        ..snapshot()
    };
    let s = summary(|s| {
        s.account_id = Some("acc-1".into());
        s.chat.has_pending_approvals = Some(true);
        s.chat.has_pending_user_input = Some(true);
        s.chat.has_actionable_proposed_plan = Some(true);
    });
    let d = to_value(&detail(&s, &snap));
    let chat = &d["chat"];
    assert_eq!(chat["model"], "claude-fable-5-1[1m]");
    assert_eq!(chat["options"], json!({ "effort": "high" }));
    assert_eq!(chat["runtimeMode"], "full-access");
    assert_eq!(chat["home"], "account");
    assert_eq!(chat["accountLabel"], "jasperclaude");
    assert_eq!(chat["lastError"], "boom");
    assert_eq!(chat["turnCount"], 2, "two started turns (t1, t2): counted by order, not by head.turn_count or checkpoints");
    assert_eq!(chat["continueAfterRestart"], true);
    assert_eq!(chat["contextWindow"], json!({ "usedTokens": 50_000, "maxTokens": 200_000, "percentUsed": 25, "compactsAutomatically": true }));
    assert_eq!(
        chat["supports"],
        json!({ "planMode": true, "rollback": true, "compaction": true, "backgroundTasks": true, "taskStop": true, "goals": null })
    );
    assert_eq!(chat["goal"], Value::Null, "a snapshot without a goal");
    let approval = &d["pending"]["approvals"][0];
    assert_eq!(approval["requestId"], "r1");
    assert_eq!(approval["tool"], json!({ "name": "Bash", "input": { "command": "rm -rf build" } }));
    assert_eq!(decisions(approval), ["accept", "acceptForSession", "decline", "cancel"]);
    let q = &d["pending"]["questions"][0];
    assert_eq!(q["responseMode"], "blocking");
    assert_eq!(q["questions"][0]["index"], 1);
    assert_eq!(q["questions"][0]["isSecret"], true);
    assert_eq!(q["questions"][0]["allowCustomAnswer"], true);
    assert_eq!(d["plan"], json!({ "planId": "p1", "markdown": "# Plan\n\ndo x", "truncated": false, "actionable": true }));
    let subagent = &d["subagents"][0];
    assert_eq!((&subagent["id"], &subagent["status"], &subagent["lastToolName"]), (&json!("task-9"), &json!("completed"), &json!("Read")));
    assert_eq!(d["lastReply"], json!({ "turnId": "t2", "text": "part one\n\npart two", "truncated": false, "completedAt": stamp(3) }));
}

fn decisions(approval: &Value) -> Vec<&str> {
    approval["decisions"].as_array().unwrap().iter().map(|option| option["decision"].as_str().unwrap()).collect()
}

/// pending views: advertised decisions win over the default four; a message-mode question is dismissible
#[test]
fn advertised_decisions_win_over_the_default_four() {
    let snap = ThreadSnapshotPayload {
        pending: pending(json!({
            "approvals": [{ "requestId": "r2", "requestKind": "permission", "createdAt": stamp(1),
                "options": [{ "decision": "accept", "label": "Allow once", "hint": "from another host version" }, { "decision": "decline", "label": "Deny", "warning": "w" }] }],
            "userInputs": [{ "requestId": "q2", "createdAt": stamp(2), "dismissible": true, "responseMode": "message",
                "questions": [{ "id": "x", "header": "H", "question": "X?", "options": [], "multiSelect": true, "allowCustomAnswer": true }] }]
        })),
        ..snapshot()
    };
    let views = to_value(&pending_approval_views(&snap));
    assert_eq!(
        views[0]["decisions"],
        json!([{ "decision": "accept", "label": "Allow once" }, { "decision": "decline", "label": "Deny", "warning": "w" }])
    );
    let none_advertised = ThreadSnapshotPayload {
        pending: pending(
            json!({ "approvals": [{ "requestId": "r3", "requestKind": "command", "createdAt": stamp(3), "options": [] }], "userInputs": [] }),
        ),
        ..snapshot()
    };
    let views = to_value(&pending_approval_views(&none_advertised));
    assert_eq!(decisions(&views[0]), ["accept", "acceptForSession", "decline", "cancel"]);
    let q = &to_value(&pending_question_views(&snap))[0];
    assert_eq!((&q["responseMode"], &q["dismissible"], &q["questions"][0]["multiSelect"]), (&json!("message"), &json!(true), &json!(true)));
}

/// pending views: an approval's reason is shown when the provider gave one
#[test]
fn an_approvals_reason_is_shown_when_given() {
    let snap = ThreadSnapshotPayload {
        pending: pending(json!({ "approvals": [
            { "requestId": "r4", "requestKind": "command", "createdAt": stamp(1), "detail": "rm -rf build", "reason": "Matched an ask rule" },
            { "requestId": "r5", "requestKind": "command", "createdAt": stamp(2) }
        ], "userInputs": [] })),
        ..snapshot()
    };
    let views = to_value(&pending_approval_views(&snap));
    assert_eq!(views[0]["reason"], "Matched an ask rule");
    assert_eq!(views[1].get("reason"), None);
}

/// buildViewContext reads registry, accounts and providers and tolerates a failing providers call
#[rt::test]
async fn build_view_context_tolerates_a_failing_providers_call() {
    let ok = |body: Value| DaemonResponse { status: 200, body };
    let mut thread = snapshot();
    thread.head.account_id = "acc-1".into();
    let session = SessionSummary { account_id: Some("acc-1".into()), ..chat_summary() };
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, "/api/registry", ok(json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [
            { "id": "claude", "kind": "agent", "name": "Claude Code", "bin": ["claude"], "enabled": true, "installState": "idle", "chat": { "adapter": "claude" } },
            { "id": "deepseek", "kind": "agent", "name": "DeepSeek", "bin": ["deepseek"], "enabled": false, "installState": "idle" }
        ] })))
        .on(DaemonMethod::Get, "/api/agent-accounts", ok(json!({
            "accounts": [{ "id": "acc-1", "agent": "claude", "label": "jasperclaude", "email": null, "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) }],
            "defaults": { "claude": "acc-1", "codex": null, "grok": null }
        })))
        .on(DaemonMethod::Get, "/api/agent/providers", DaemonResponse { status: 503, body: json!({ "error": { "code": "HOST_UNAVAILABLE", "message": "restarting" } }) })
        .on(DaemonMethod::Get, "/api/sessions", ok(to_value(&[session])))
        .on(DaemonMethod::Get, "/api/sessions/c1/thread", ok(json!({ "kind": "snapshot", "thread": to_value(&thread) })));
    let d = to_value(&chat_detail(&*api, "c1").await.unwrap());
    assert_eq!(d["adapter"], "claude");
    assert_eq!(d["chat"]["accountLabel"], "jasperclaude");
    assert_eq!(
        d["chat"]["supports"],
        json!({ "planMode": false, "rollback": false, "compaction": false, "backgroundTasks": false, "taskStop": false, "goals": null })
    );
}

/// Not in the TS suite: the reads of a `Promise.all` go on when one fails.
#[rt::test]
async fn a_chat_that_cannot_be_read_does_not_stop_the_other_reads() {
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, "/api/sessions", DaemonResponse { status: 200, body: to_value(&[chat_summary()]) })
        .on(DaemonMethod::Get, "/api/sessions/c1/thread", DaemonResponse { status: 503, body: json!({}) });
    assert!(chat_detail(&*api, "c1").await.is_err());
    let paths: Vec<String> = api.calls.borrow().iter().map(|call| call.path.clone()).collect();
    for path in ["/api/registry", "/api/agent-accounts", "/api/agent/providers"] {
        assert!(paths.iter().any(|called| called == path), "{path} was not asked: {paths:?}");
    }
}

/// the context meter skips a row without a usable reading, as the host's snapshot drop rule expects
#[test]
fn the_context_meter_skips_a_row_without_a_usable_reading() {
    let window = context_window(&[json!({ "usedTokens": 50_000, "maxTokens": 200_000 }), json!({ "maxTokens": 200_000 })]);
    assert_eq!(window, json!({ "usedTokens": 50_000, "maxTokens": 200_000, "percentUsed": 25 }));
    assert_eq!(context_window(&[Value::Null]), Value::Null);
}

/// planView reports a plan the snapshot's wire slimming already cut as truncated
#[test]
fn a_plan_the_wire_already_cut_is_truncated() {
    let snap = items(vec![row("turn.proposed.completed", json!({ "planId": "p", "planMarkdown": "計画…", "truncated": true }))]);
    let plan = to_value(&detail(&chat_summary(), &snap).plan);
    assert_eq!(plan, json!({ "planId": "p", "markdown": "計画…", "truncated": true, "actionable": true }));
}

/// the context meter's percentUsed is clamped to 100, as the GUI's ring is; the raw token counts are kept
#[test]
fn the_context_meters_percentage_stops_at_100() {
    let over = context_window(&[json!({ "usedTokens": 250_000, "maxTokens": 200_000 })]);
    assert_eq!(over, json!({ "usedTokens": 250_000, "maxTokens": 200_000, "percentUsed": 100 }));
    assert_eq!(context_window(&[json!({ "usedTokens": 200_000, "maxTokens": 200_000 })])["percentUsed"], 100);
}

/// lastReply is the turn's answer: Codex commentary (the fold's messageKind) is left out while the turn has an answer
#[test]
fn last_reply_leaves_commentary_out_while_there_is_an_answer() {
    let answer = "Fixed: the parser skipped empty lines.";
    let codex = items(vec![
        said(USER, "fix the parser"),
        commentary("I'll look at the failing test first."),
        commentary("Now running the suite."),
        ThreadMessageItem { message_kind: Some(ThreadMessageKind::Answer), ..message(ASSISTANT, answer) }.into(),
    ]);
    let reply = to_value(&detail(&chat_summary(), &codex).last_reply);
    assert_eq!(reply, json!({ "turnId": "t1", "text": answer, "truncated": false, "completedAt": stamp(1) }));
    // Without a phase (Claude, an older Codex) every assistant message of the turn is its answer, as before.
    assert_eq!(reply_text(&items(vec![said(ASSISTANT, "Looking."), said(ASSISTANT, "Done.")])), "Looking.\n\nDone.");
}

/// a turn with no answer at all ends on its last commentary, as the GUI's timeline does; a subagent's commentary never counts
#[test]
fn a_turn_with_no_answer_ends_on_its_last_commentary() {
    // Interrupted before its answer (and every Codex goal turn the goal-aware Stop paused, then interrupted).
    let last = "Two tests fail on empty lines; fixing the tokenizer next.";
    let cut = ThreadSnapshotPayload {
        turns: vec![Turn { state: TurnState::Interrupted, ..turn() }],
        ..items(vec![said(USER, "fix the parser"), commentary("I'll start with the tests."), commentary(last)])
    };
    let reply = to_value(&detail(&chat_summary(), &cut).last_reply);
    assert_eq!(
        reply,
        json!({ "turnId": "t1", "text": last, "truncated": false, "completedAt": stamp(1) }),
        "the last commentary alone, never the narration joined"
    );
    // A subagent narrates inside the parent's turn: its commentary is its own, never the parent's last word.
    let sub = |text: &str| -> ThreadItem {
        ThreadMessageItem { message_kind: Some(ThreadMessageKind::Commentary), agent_id: Some("task-9".into()), ..message(ASSISTANT, text) }.into()
    };
    let narrated = items(vec![commentary("I'll start with the tests."), sub("Reading the tokenizer.")]);
    assert_eq!(reply_text(&narrated), "I'll start with the tests.");
    assert_eq!(reply_text(&items(vec![said(USER, "fix the parser"), sub("Reading the tokenizer.")])), "", "only a subagent spoke");
    // An answer, however short, wins over any amount of narration.
    assert_eq!(reply_text(&items(vec![said(ASSISTANT, "Fixed."), commentary("Checking once more.")])), "Fixed.");
}

/// plan.actionable is judged on the snapshot with the host's own rule, never on the summary flag one poll behind
#[test]
fn plan_actionable_is_judged_on_the_snapshot() {
    let flagged = |flag| summary(|s| s.chat.has_actionable_proposed_plan = Some(flag));
    // Just implemented (implement_plan {wait:false} reads this): the summary still flags the plan it was sent for.
    let implementing = ThreadMessageItem { turn_id: Some("t2".into()), ..message(USER, "PLEASE IMPLEMENT THIS PLAN:\n# p1") };
    let sent = items(vec![plan_row("p1", "# p1"), implementing.into()]);
    let plan = to_value(&detail(&flagged(true), &sent).plan);
    assert_eq!(plan, json!({ "planId": "p1", "markdown": "# p1", "truncated": false, "actionable": false }));
    // Just proposed: the summary has not flagged it yet.
    assert!(detail(&flagged(false), &items(vec![plan_row("p1", "# p1")])).plan.unwrap().actionable);
}

/// A roster row as the host folds it; `text` supplies its title, progress and error.
fn roster_row(i: i64, status: RuntimeSubagentStatus, text: impl Fn(&str) -> String) -> Rc<RuntimeSubagent> {
    Rc::new(RuntimeSubagent {
        title: text("Title"),
        effort: Some("high".into()),
        status,
        progress: Some(text("Progress")),
        last_tool_name: Some("Read".into()),
        error: Some(text("Error")),
        attempt: Some(1),
        first_seen_at: stamp(i),
        started_at: Some(stamp(i)),
        completed_at: (status != RuntimeSubagentStatus::Running).then(|| stamp(i + 1)),
        updated_at: stamp(i + 1),
        ..roster_agent(&format!("task-{i}"))
    })
}

/// a subagent's title, progress and error are capped at 200 code points in a session view, a cut ending in "…"
#[test]
fn a_subagents_texts_are_capped_at_200_code_points() {
    let long = "é".repeat(150) + &"🙂".repeat(100);
    let roster = vec![
        roster_row(1, RuntimeSubagentStatus::Failed, |_| long.clone()),
        roster_row(2, RuntimeSubagentStatus::Completed, |label| format!("{label}: short")),
    ];
    let d = detail(&chat_summary(), &ThreadSnapshotPayload { roster, ..snapshot() });
    let [cut, whole] = &d.subagents[..] else { panic!("{} subagents", d.subagents.len()) };
    let expected = "é".repeat(150) + &"🙂".repeat(49) + "…";
    assert_eq!(code_points(&expected), 200);
    for text in [&cut.title, &cut.progress, &cut.error] {
        assert_eq!(text.as_ref(), Some(&expected), "cut on a code point, never inside a surrogate pair");
    }
    let texts = [&whole.title, &whole.progress, &whole.error].map(|text| text.as_deref().unwrap());
    assert_eq!(texts, ["Title: short", "Progress: short", "Error: short"]);
    assert_eq!(to_value(&d).get("subagentsTruncated"), None, "a detail that fits is not flagged");
}

/// a session detail keeps within the result cap: 100 long subagents beside a 16 KB plan and reply shed settled rows oldest first, then
/// live ones; every other field stays whole
#[test]
fn a_session_detail_keeps_within_the_result_cap() {
    let long = |label: &str, i: i64| format!("{label} of agent {i}: {}", "a long line of narration ".repeat(60));
    // Every tenth row still running; the rest settled.
    let roster: Vec<_> = (0..100)
        .map(|i| roster_row(i, if i % 10 == 9 { RuntimeSubagentStatus::Running } else { RuntimeSubagentStatus::Completed }, |label| long(label, i)))
        .collect();
    let ids: Vec<String> = roster.iter().map(|r| r.id.clone()).collect();
    let plan = format!("# Plan\n{}", "1. a step of the plan\n".repeat(800))[..16_000].to_owned();
    let reply = format!("Done. {}", "the reply goes on ".repeat(1_000))[..16_000].to_owned();
    let snap = ThreadSnapshotPayload {
        roster,
        pending: pending(
            json!({ "approvals": [{ "requestId": "r1", "requestKind": "command", "createdAt": stamp(5), "detail": "rm -rf build" }], "userInputs": [] }),
        ),
        ..items(vec![
            said(USER, "go"),
            said(ASSISTANT, &reply),
            plan_row("p1", &plan),
            approval_row(json!({ "requestId": "r1", "requestKind": "command", "detail": "rm -rf build",
                "args": { "toolName": "Bash", "input": { "command": "rm -rf build" } } })),
        ])
    };
    let s = summary(|s| s.chat.has_pending_approvals = Some(true));
    let d = detail(&s, &snap);
    assert!(session_bytes(&d) <= 60_000, "{} bytes", session_bytes(&d));

    assert!(d.subagents_truncated);
    // Required text and pending request data stay whole when the roster is shed.
    assert_eq!(d.plan.as_ref().unwrap().markdown, plan);
    assert_eq!(d.last_reply.as_ref().unwrap().text, reply);
    assert_eq!(d.pending.approvals[0].request_id, "r1");
    // Settled rows go first, oldest first; the live ones stay while there is room. Kept rows keep the roster's order.
    let kept: Vec<String> = d.subagents.iter().map(|s| s.id.clone()).collect();
    let picked = |live: bool| ids.iter().enumerate().filter(|(i, _)| (i % 10 == 9) == live).map(|(_, id)| id.clone()).collect::<Vec<_>>();
    let (live, settled) = (picked(true), picked(false));
    assert_eq!(kept, ids.iter().filter(|id| kept.contains(id)).cloned().collect::<Vec<_>>());
    assert!(live.iter().all(|id| kept.contains(id)), "every live row is kept");
    let kept_settled: Vec<String> = kept.iter().filter(|id| settled.contains(id)).cloned().collect();
    assert!(!kept_settled.is_empty() && kept_settled.len() < settled.len(), "{} settled rows kept", kept_settled.len());
    assert_eq!(kept_settled, settled[settled.len() - kept_settled.len()..], "the newest settled rows");
    // With only live rows over the cap, the oldest live rows go.
    let roster = (0..100).map(|i| roster_row(i, RuntimeSubagentStatus::Running, |label| long(label, i))).collect();
    let all_live = detail(&s, &ThreadSnapshotPayload { roster, ..snap });
    assert!(session_bytes(&all_live) <= 60_000, "{} bytes", session_bytes(&all_live));
    assert!(all_live.subagents_truncated);
    let kept_live: Vec<String> = all_live.subagents.iter().map(|s| s.id.clone()).collect();
    assert_eq!(kept_live, ids[ids.len() - kept_live.len()..], "the newest live rows");
}

/// A thread with a plan and a reply, and, with `request`, an open approval of that command.
fn plan_and_reply(plan: &str, reply: &str, request: Option<&str>) -> ThreadSnapshotPayload {
    let mut rows = vec![
        said(USER, "plan it"),
        said(ASSISTANT, reply),
        plan_row("p1", plan),
        row("context-window.updated", json!({ "usedTokens": 50_000, "maxTokens": 200_000 })),
    ];
    let mut approvals = Vec::new();
    if let Some(request) = request {
        rows.push(approval_row(json!({ "requestId": "r1", "requestKind": "command", "detail": request,
            "args": { "toolName": "Bash", "input": { "command": request } } })));
        approvals.push(json!({ "requestId": "r1", "requestKind": "command", "createdAt": stamp(5), "detail": request }));
    }
    ThreadSnapshotPayload { pending: pending(json!({ "approvals": approvals, "userInputs": [] })), ..items(rows) }
}

/// a plan and a reply of 16 384 wide characters pass the cap on their own: the reply is cut by bytes first, then the plan, on
/// code-point boundaries, each marked truncated; every other field stays whole
#[test]
fn a_wide_reply_is_cut_by_bytes_then_the_plan() {
    let plan = "漢".repeat(16_384); // 49 152 bytes of UTF-8
    let reply = "😀".repeat(16_384); // 65 536 bytes
    let request = "確認".repeat(2_048); // 4 096 characters, 12 288 bytes: whole in the approval view
    let detail_of = |plan: &str, reply: &str, pending: bool| {
        let s = summary(|s| s.chat.has_pending_approvals = Some(pending));
        detail(&s, &plan_and_reply(plan, reply, pending.then_some(&request)))
    };
    for pending in [false, true] {
        let d = detail_of(&plan, &reply, pending);
        let label = if pending { "with a large request open" } else { "alone" };
        assert!(session_bytes(&d) <= 60_000, "{label}: {} bytes", session_bytes(&d));

        // Unrelated model and usage fields remain usable under budget pressure.
        assert_eq!(d.chat.model, "claude-fable-5-1[1m]");
        assert_eq!(to_value(&d.chat.context_window), json!({ "usedTokens": 50_000, "maxTokens": 200_000, "percentUsed": 25 }));
        let (cut_reply, cut_plan) = (d.last_reply.as_ref().unwrap(), d.plan.as_ref().unwrap());
        assert!(cut_reply.truncated, "{label}: the reply is marked cut");
        assert!(reply.starts_with(&cut_reply.text) && cut_reply.text.len() < reply.len(), "{label}: the reply keeps a head, whole code points");
        if pending {
            // The request stays whole, so the reply alone cannot make room: it is cut to nothing, then the plan is cut too.
            assert_eq!(cut_reply.text, "");
            assert!(cut_plan.truncated, "the plan is marked cut");
            let head = &cut_plan.markdown;
            assert!(plan.starts_with(head) && !head.is_empty() && head.len() < plan.len(), "the plan keeps a head, whole code points");
            assert_eq!(d.pending.approvals[0].detail.as_ref(), Some(&request));
        } else {
            // The reply goes first, and cutting it made room: the plan is left whole, since the cut stops as soon as the detail fits.
            assert!(!cut_reply.text.is_empty(), "a head of the reply is kept");
            assert_eq!(to_value(cut_plan), json!({ "planId": "p1", "markdown": plan, "truncated": false, "actionable": true }));
        }
    }
    // A text already marked cut (a plan over 16 384 characters, capped by plan_view) is cut further by bytes, flag kept.
    let longer = detail_of(&"😀".repeat(16_385), &reply, false);
    let (cut_reply, cut_plan) = (longer.last_reply.as_ref().unwrap(), longer.plan.as_ref().unwrap());
    assert_eq!((cut_reply.text.as_str(), cut_reply.truncated, cut_plan.truncated), ("", true, true));
    assert!("😀".repeat(16_384).starts_with(&cut_plan.markdown) && !cut_plan.markdown.is_empty(), "a head of the plan");
    assert!(session_bytes(&longer) <= 60_000, "{} bytes", session_bytes(&longer));
    // Nothing is cut that fits.
    let small = detail_of("# Plan", "Done.", false);
    assert_eq!(to_value(&small.plan), json!({ "planId": "p1", "markdown": "# Plan", "truncated": false, "actionable": true }));
    let whole = small.last_reply.unwrap();
    assert_eq!((whole.text.as_str(), whole.truncated), ("Done.", false));
}

/// chat.goal is the summary's unfinished goal, its objective cut to 200 code points ending in "…"; a session without one reads null
#[test]
fn chat_goal_is_the_summarys_unfinished_goal() {
    let long = "é".repeat(150) + &"🙂".repeat(100); // 250 code points
    let cut = "é".repeat(150) + &"🙂".repeat(49) + "…";
    assert_eq!(code_points(&cut), 200, "cut on a code point, never inside a surrogate pair");
    assert_eq!(listed_goal(&with_goal(&long, AgentGoalStatus::Active, false)), json!({ "objective": cut, "status": "active", "continuing": false }));
    assert_eq!(
        listed_goal(&with_goal("Ship it", AgentGoalStatus::Active, false)),
        json!({ "objective": "Ship it", "status": "active", "continuing": false }),
        "a short objective is whole"
    );
    assert_eq!(listed_goal(&chat_summary()), Value::Null, "no goal field (a daemon from before goals)");
    assert_eq!(listed_goal(&summary(|s| s.chat.goal = Some(None))), Value::Null);
}

/// chat.goal tells a goal that stopped short from a finished session, which reason alone cannot: every settled turn reads "completed"
#[test]
fn chat_goal_tells_a_goal_that_stopped_short() {
    for status in [AgentGoalStatus::Paused, AgentGoalStatus::Blocked, AgentGoalStatus::BudgetLimited, AgentGoalStatus::UsageLimited] {
        let v = view(&with_goal("Ship it", status, false));
        assert_eq!((v.reason, v.chat.unwrap().goal.map(|goal| goal.status)), (Some(SessionReason::Completed), Some(status)));
    }
}

/// chat.goal reads the summary defensively, as the GUI's tab marker does: a finished goal, or one without a usable objective or status,
/// is null
///
/// The malformed ones as the views meet them: a summary off the wire.
#[rt::test]
async fn chat_goal_reads_the_summary_defensively() {
    for (label, goal, expected) in [
        ("complete", json!({ "objective": "Ship it", "status": "complete", "continuing": false }), Value::Null),
        ("failed", json!({ "objective": "Ship it", "status": "failed", "continuing": false }), Value::Null),
        ("malformed", json!("Ship it"), Value::Null),
        (
            "continuing counts only when it is really true",
            json!({ "objective": "Ship it", "status": "active", "continuing": "yes" }),
            json!({ "objective": "Ship it", "status": "active", "continuing": false }),
        ),
    ] {
        let mut row = to_value(&chat_summary());
        row["goal"] = goal;
        let api = FakeDaemonApi::new().on(DaemonMethod::Get, "/api/sessions", DaemonResponse { status: 200, body: json!([row]) });
        let read = find_session(&*api, "c1").await.unwrap();
        assert_eq!(listed_goal(&read), expected, "{label}");
        assert_eq!(read.chat.latest_turn, chat_summary().chat.latest_turn, "{label}: the rest of the row stays");
    }
}

/// `summary` with the daemon wire activity when a provider continues a goal between turns.
fn working(s: SessionSummary) -> SessionSummary {
    let activity = SessionActivity { state: SessionActivityState::Working, attention: None, last_output_at: None, needs_attention_at: Some(None) };
    SessionSummary { activity: Some(activity), ..s }
}

/// goal-continuing: between two turns of a goal the provider continues by itself, a settled turn reads working (the ladder's own rung)
/// with no finished stamp
#[test]
fn a_goal_continuing_between_turns_reads_working() {
    let v = view(&working(codex_goal(AgentGoalStatus::Active, true)));
    assert_eq!(
        (v.reason, v.status, v.attention, v.needs_attention_at),
        (Some(SessionReason::GoalContinuing), SessionActivityState::Working, None, None)
    );
    let chat = v.chat.unwrap();
    assert_eq!(chat.latest_turn.unwrap().state, TurnState::Completed, "the turn itself settled");
    assert_eq!(to_value(&chat.goal), json!({ "objective": "Migrate the parser", "status": "active", "continuing": true }));
    // The same settled turn without the host's word is finished.
    assert_eq!(view(&with_goal("Migrate the parser", AgentGoalStatus::Active, false)).reason, Some(SessionReason::Completed));
}

/// the detail's goal is the fold's, a finished one too while the provider's last update carries it, with every fact the provider reported
/// and nothing else; list_sessions shows only an unfinished one
#[test]
fn the_details_goal_is_the_folds() {
    // Codex and Grok report a met goal as `complete` and keep it.
    let mut done = json!({ "objective": "Make the suite green", "status": "complete", "goalId": "g-7", "rounds": 3, "lastCheck": "All 412 tests pass.",
        "tokensUsed": 120_000, "tokenBudget": 500_000, "elapsedMs": 754_000, "setAt": stamp(0), "updatedAt": stamp(9) });
    // The host drops a finished goal from the summary, so nothing says it continues.
    let s = summary(|s| s.chat.goal = Some(None));
    let d = detail(&s, &ThreadSnapshotPayload { goal: thread_goal(done.clone()), ..snapshot() });
    done["continuing"] = false.into();
    done.as_object_mut().unwrap().remove("goalId");
    assert_eq!(to_value(&d.chat.goal), done, "the provider's own goal id is left out");
    assert_eq!(d.reason, Some(SessionReason::Completed));
    assert_eq!(listed_goal(&s), Value::Null);
}

/// the detail's goal is continuing on the summary's word, and get_session's supports carry the provider's goal surface
#[test]
fn the_details_goal_continues_on_the_summarys_word() {
    let codex_goals = json!({ "command": "host", "actions": ["pause", "resume", "clear"], "continuesAcrossTurns": true });
    let codex_ctx = ViewContext {
        capabilities_by_adapter: capabilities(
            "codex",
            json!({ "sessionModelSwitch": "in-session", "supportsConversationRollback": true, "showPlanModeToggle": true, "reportsContextWindow": true,
                "compaction": { "type": "native" }, "goals": codex_goals }),
        ),
        ..ctx()
    };
    let goal = json!({ "objective": "Migrate the parser", "status": "active", "phase": "executing", "tokensUsed": 40_000, "tokenBudget": null, "updatedAt": stamp(4) });
    let snap = ThreadSnapshotPayload { head: codex_head(), goal: thread_goal(goal.clone()), ..snapshot() };
    let d = session_detail(&codex_goal(AgentGoalStatus::Active, true), &snap, &codex_ctx);
    let mut expected = goal;
    expected["continuing"] = true.into();
    assert_eq!(to_value(&d.chat.goal), expected, "a budget the provider cleared stays null; an unreported fact is absent");
    assert_eq!(d.reason, Some(SessionReason::GoalContinuing));
    assert_eq!(to_value(&d.chat.supports.goals), codex_goals);
    let continuing = |s: &SessionSummary| session_detail(s, &snap, &codex_ctx).chat.goal.unwrap().continuing;
    assert!(!continuing(&codex_goal(AgentGoalStatus::Active, false)));
    assert!(!continuing(&SessionSummary { ref_id: "codex".into(), ..chat_summary() }), "a summary without the field");
}

/// The detail's goal for a Codex snapshot whose goal has `status`, as JSON.
fn migrating(s: &SessionSummary, status: AgentGoalStatus) -> Value {
    let goal = thread_goal(json!({ "objective": "Migrate the parser", "status": status, "updatedAt": stamp(6) }));
    to_value(&detail(s, &ThreadSnapshotPayload { head: codex_head(), goal, ..snapshot() }).chat.goal)
}

/// a stale summary's continuing never outlives the snapshot's goal: only an active goal continues, as the host's own predicate has it
#[test]
fn a_stale_continuing_never_outlives_the_snapshots_goal() {
    // Right after send_message "/goal pause": the snapshot says paused, while the summary, one host poll behind, still says continuing.
    let stale = codex_goal(AgentGoalStatus::Active, true);
    assert_eq!(
        migrating(&stale, AgentGoalStatus::Paused),
        json!({ "objective": "Migrate the parser", "status": "paused", "continuing": false, "updatedAt": stamp(6) })
    );
    for status in STOPPED {
        assert_eq!(migrating(&stale, status)["continuing"], false, "{status}");
    }
    assert_eq!(migrating(&stale, AgentGoalStatus::Active)["continuing"], true);
}

/// goals: a goal an Orquester update holds reads paused, continuing and heldForUpdate, in a list and in a detail, the GUI's
/// "paused for update"
#[test]
fn a_goal_an_update_holds_reads_held_for_update() {
    // The host's own reading of a hold: `paused`, and continuing; its predicate needs an `active` goal otherwise.
    let held = codex_goal(AgentGoalStatus::Paused, true);
    let v = view(&working(held.clone()));
    assert_eq!(
        to_value(&v.chat.unwrap().goal),
        json!({ "objective": "Migrate the parser", "status": "paused", "continuing": true, "heldForUpdate": true })
    );
    assert_eq!(
        (v.reason, v.status, v.attention),
        (Some(SessionReason::GoalContinuing), SessionActivityState::Working, None),
        "the tab reads working: no finished stamp mid-deploy"
    );
    assert_eq!(
        migrating(&held, AgentGoalStatus::Paused),
        json!({ "objective": "Migrate the parser", "status": "paused", "continuing": true, "heldForUpdate": true, "updatedAt": stamp(6) })
    );
    // Set going again since the summary was read: the goal continues, held no longer.
    assert_eq!(
        migrating(&held, AgentGoalStatus::Active),
        json!({ "objective": "Migrate the parser", "status": "active", "continuing": true, "updatedAt": stamp(6) })
    );
    // Ended, blocked or limited during its final turn: nothing continues and nothing is held.
    for status in STOPPED {
        assert_eq!(
            migrating(&held, status),
            json!({ "objective": "Migrate the parser", "status": status, "continuing": false, "updatedAt": stamp(6) })
        );
    }
    // The user's own pause is never a hold, in a list or a detail.
    let user_paused = codex_goal(AgentGoalStatus::Paused, false);
    assert_eq!(listed_goal(&user_paused), json!({ "objective": "Migrate the parser", "status": "paused", "continuing": false }));
    assert_eq!(
        migrating(&user_paused, AgentGoalStatus::Paused),
        json!({ "objective": "Migrate the parser", "status": "paused", "continuing": false, "updatedAt": stamp(6) })
    );
}

/// the detail's cleared or missing goal overrides a stale continuing summary
#[test]
fn a_cleared_or_missing_goal_overrides_a_stale_summary() {
    let s = with_goal("Ship it", AgentGoalStatus::Active, true);
    assert_eq!(detail(&s, &ThreadSnapshotPayload { goal: Some(None), ..snapshot() }).chat.goal, None);
    assert_eq!(detail(&s, &snapshot()).chat.goal, None, "an older host's snapshot has no goal field");
}

/// the detail's goal text is cut in code points, ending in "…": an objective at 4 000, a last check at 2 000, a phase at 200; an
/// objective at the limit stays whole
#[test]
fn the_details_goal_texts_are_cut_in_code_points() {
    let goal_of = |goal: Value| detail(&chat_summary(), &ThreadSnapshotPayload { goal: thread_goal(goal), ..snapshot() }).chat.goal.unwrap();
    let g = goal_of(json!({
        "objective": "o".repeat(2_500) + &"🙂".repeat(2_500), // 5 000 code points
        "status": "blocked",
        "phase": "p".repeat(300),
        "lastCheck": "c".repeat(1_000) + &"漢".repeat(1_500), // 2 500
        "updatedAt": stamp(5)
    }));
    assert_eq!(
        to_value(&g),
        json!({ "objective": "o".repeat(2_500) + &"🙂".repeat(1_499) + "…", "status": "blocked", "continuing": false,
            "phase": "p".repeat(199) + "…", "lastCheck": "c".repeat(1_000) + &"漢".repeat(999) + "…", "updatedAt": stamp(5) })
    );
    let lengths = [&g.objective, g.last_check.as_ref().unwrap(), g.phase.as_ref().unwrap()].map(|text| code_points(text));
    assert_eq!(lengths, [4_000, 2_000, 200]);
    let longest = "🙂".repeat(4_000); // Claude's and Codex's own limit, in code points
    assert_eq!(goal_of(json!({ "objective": longest, "status": "active", "updatedAt": stamp(5) })).objective, longest);
}

/// a goal at its caps stays whole beside a 16 KB plan and reply and a large request: fitDetail cuts the reply, then the plan, to make
/// room, never the goal
#[test]
fn a_goal_at_its_caps_stays_whole() {
    let goal = json!({ "objective": "😀".repeat(5_000), "status": "active", "phase": "😀".repeat(300), "rounds": 12, "lastCheck": "😀".repeat(2_500),
        "tokensUsed": 1_000_000, "tokenBudget": 2_000_000, "elapsedMs": 3_600_000, "setAt": stamp(0), "updatedAt": stamp(9) });
    let plan = "漢".repeat(16_384);
    let request = "確認".repeat(2_048);
    let snap = ThreadSnapshotPayload { goal: thread_goal(goal), ..plan_and_reply(&plan, &"😀".repeat(16_384), Some(&request)) };
    let d = detail(&summary(|s| s.chat.has_pending_approvals = Some(true)), &snap);
    assert!(session_bytes(&d) <= 60_000, "{} bytes", session_bytes(&d));

    // The wire goal facts and request are protected from text shedding.
    assert_eq!(
        to_value(&d.chat.goal),
        json!({ "objective": "😀".repeat(3_999) + "…", "status": "active", "continuing": false, "phase": "😀".repeat(199) + "…", "rounds": 12,
            "lastCheck": "😀".repeat(1_999) + "…", "tokensUsed": 1_000_000, "tokenBudget": 2_000_000, "elapsedMs": 3_600_000, "setAt": stamp(0),
            "updatedAt": stamp(9) })
    );
    assert_eq!(d.pending.approvals[0].detail.as_ref(), Some(&request));
    assert_eq!(code_points(&d.chat.goal.unwrap().objective), 4_000);
    let (cut_reply, cut_plan) = (d.last_reply.unwrap(), d.plan.unwrap());
    assert_eq!((cut_reply.text.as_str(), cut_reply.truncated, cut_plan.truncated), ("", true, true));
    assert!(plan.starts_with(&cut_plan.markdown) && !cut_plan.markdown.is_empty(), "the plan keeps a head");
}

/// a workflow run lists its coordinator with the run's progress, then its members by phase and slot; no host path is shown
#[test]
fn a_workflow_run_lists_its_coordinator_then_its_members() {
    let d = to_value(&detail(&chat_summary(), &ThreadSnapshotPayload { roster: workflow_roster(), ..snapshot() }));
    let rows = d["subagents"].as_array().unwrap();
    // The members follow their coordinator; task-late, first seen between them, comes after the run.
    let ids: Vec<&str> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["task-early", WF, "wf-7:wf:1", "wf-7:wf:2", "wf-7:wf:3", "task-late"]);
    let [_, coordinator, retried, failed, running, _] = &rows[..] else { panic!("{} rows", rows.len()) };
    assert_eq!(
        *coordinator,
        json!({
            "id": WF, "kind": "workflow", "agentKind": "background", "title": "Audit the frame pipeline", "status": "running", "startedAt": stamp(10),
            "completedAt": null, "workflowName": "frame-audit", "runId": "run-3f9a",
            "workflow": {
                "agents": 3, "statuses": { "completed": 1, "failed": 1, "running": 1 },
                "phases": [
                    { "index": 1, "title": "Analyze", "state": "done", "agents": 2, "settled": 2 },
                    { "index": 2, "title": "Synthesize", "state": "running", "agents": 1, "settled": 0 }
                ]
            },
            "usage": { "totalTokens": 90_000, "toolUses": 41, "durationMs": 120_000 }
        })
    );
    assert_eq!(
        *retried,
        json!({
            "id": "wf-7:wf:1", "kind": "workflow_agent", "agentKind": "agent", "title": "analyze:fframes", "status": "completed", "model": "sonnet",
            "startedAt": stamp(11), "completedAt": stamp(20), "parentAgentId": WF, "agentIndex": 1, "phaseIndex": 1, "phaseTitle": "Analyze",
            "attempt": 2, "usage": { "totalTokens": 30_000, "toolUses": 12, "durationMs": 40_000 }, "result": "Found 3 dropped frames in decoder.ts"
        })
    );
    assert_eq!(failed["error"], "Timed out reading the capture");
    assert_eq!(failed.get("attempt"), None, "a first attempt is not stated");
    assert_eq!((&running["phaseIndex"], &running["progress"], &running["lastToolName"]), (&json!(2), &json!("Merging findings"), &json!("Read")));
    assert!(!stringify(&d).contains("/home/u/.claude"), "the run's script and transcript paths stay on the host");
}

/// a subagent's result is a bounded preview, cut like its other text
#[test]
fn a_subagents_result_is_a_bounded_preview() {
    let roster = vec![Rc::new(RuntimeSubagent { result: Some("r".repeat(5_000)), ..roster_agent("task-1") })];
    let d = detail(&chat_summary(), &ThreadSnapshotPayload { roster, ..snapshot() });
    let result = d.subagents[0].result.as_deref().unwrap();
    assert_eq!(code_points(result), 200);
    assert!(result.ends_with('…'));
}
