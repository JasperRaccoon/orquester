//! Port of apps/daemon/src/agent-host/adapters/opencode/session.test.ts
//!
//! Lifecycle tests for the OpenCode thread session, against an **injected transport**: a fake `fetch` that answers the real routes and an
//! SSE stream the test pushes verbatim frames into. The adapter's own code (the three completion machines, the settle-before-interrupt ordering, the
//! fork-based rollback, the native-command dispatch) is what runs.
//!
//! Every assertion waits on an emitted event or on a recorded request.
mod harness;

use harness::*;
use indexmap::IndexMap;
use orq_adapter_codex_3::agent_host::adapters::opencode::testing::woken::{
    CompactionPromptInput, WokenReplyInput, compaction_continues, compaction_prompt, compaction_summary,
};
use orq_adapter_opencode_1::agent_host::adapters::opencode::session_tools::{OpenCodeSessionToolsLaunch, open_code_session_tools_server_name};
use orq_adapter_opencode_4::agent_host::adapters::opencode::session::{OpenCodeStopInput, StartOpenCodeSessionInput};
use orq_adapter_opencode_4::agent_host::adapters::opencode::testing::host::create_host_ingestion;
use orq_agent_host_boxes_1::agent_host::adapter::{APPROVAL_REDIRECT_MESSAGE, ApprovalResponseOptions, RollbackTarget, SendTurnInput};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, AttachmentRef, DomainEvent, DomainEventBase, InteractionMode, ModelSelection, RuntimeMode, ThreadFoldState, ThreadRevertedPayload,
    apply_domain_event, create_empty_thread_state,
};
use rt::re;
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::rc::Rc;

const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

/// A subagent announcing itself in the order 1.18.5 emits it (fixture 12, lines 141-142): the child's own `session.created`, then the parent's `task`
/// part going `running` and naming it, the frame whose `task.started` carries the launching call.
fn announce_child(harness: &Harness, parent: &str, title: &str) {
    harness.fake.push(frame("session.created", "ses_child", json!({ "info": { "id": "ses_child", "parentID": parent, "title": title } })));
    let state = json!({
        "status": "running",
        "title": title,
        "input": { "subagent_type": "explore", "description": title, "prompt": title },
        "metadata": { "parentSessionId": parent, "sessionId": "ses_child" },
        "time": { "start": 1 }
    });
    let part = json!({
        "id": "prt_task", "messageID": "msg_task", "sessionID": parent, "type": "tool", "tool": "task", "callID": "call_task", "state": state
    });
    harness.fake.push(frame("message.part.updated", parent, json!({ "part": part })));
}

/// Drive the frames a normal turn produces, in the order 1.18.5 emits them.
fn drive_turn(harness: &Harness, session_id: &str, user_message_id: &str) {
    let push = |kind: &str, properties: Value| harness.fake.push(frame(kind, session_id, properties));
    push("message.updated", json!({ "info": { "id": user_message_id, "role": "user" } }));
    harness.fake.push(status(session_id, "busy"));
    push("message.updated", json!({ "info": { "id": "msg_assistant", "role": "assistant", "parentID": user_message_id } }));
    let opening = json!({ "id": "prt_1", "messageID": "msg_assistant", "type": "text", "text": "", "time": { "start": 1 } });
    push("message.part.updated", json!({ "part": opening }));
    push("message.part.delta", json!({ "messageID": "msg_assistant", "partID": "prt_1", "field": "text", "delta": "done" }));
    let tokens = json!({ "input": 100, "output": 5, "reasoning": 1, "cache": { "read": 10, "write": 2 } });
    let finish = json!({ "id": "prt_step", "messageID": "msg_assistant", "type": "step-finish", "reason": "stop", "tokens": tokens, "cost": 0.5 });
    push("message.part.updated", json!({ "part": finish }));
}

// --- Start / resume ---

/// a fresh session is created WITH the ruleset in the create body
#[rt::test(paused)]
async fn fresh_session_is_created_with_the_ruleset() {
    let harness = Harness::new();
    harness.start().await;
    let body = harness.fake.body_of("POST", "/session");
    assert_eq!(body["permission"][0]["permission"], "*");
    assert_eq!(body["permission"][0]["action"], "ask");
    assert_eq!(harness.types()[..3], ["session.started", "thread.started", "session.state.changed"]);
}

/// resume in the same directory reuses the session and RE-ASSERTS the ruleset
#[rt::test(paused)]
async fn resume_in_place_reasserts_the_ruleset() {
    let harness = Harness::new();
    harness.fake.has_session("ses_old", "/repo");
    harness.resume(json!({ "schemaVersion": 1, "sessionId": "ses_old" })).await.unwrap();
    assert_eq!(harness.fake.find("POST", "/session"), None, "must not create a session");
    assert!(harness.fake.find("PATCH", "/session/ses_old").is_some(), "a runtime-mode change must reach the reused session");
    assert_eq!(harness.first("session.started")["payload"]["resume"], json!({ "schemaVersion": 1, "sessionId": "ses_old" }));
}

/// resume against a confirmed 404 falls through to a fresh session
#[rt::test(paused)]
async fn resume_of_a_missing_session_starts_fresh() {
    let harness = Harness::new();
    harness.resume(json!({ "schemaVersion": 1, "sessionId": "ses_gone" })).await.unwrap();
    assert!(harness.fake.find("POST", "/session").is_some());
}

/// a rewind cannot replace a missing session with a fresh one
#[rt::test(paused)]
async fn rewind_never_starts_fresh() {
    let harness = Harness::new();
    let resume_cursor = Some(json!({ "schemaVersion": 1, "sessionId": "ses_gone" }));
    let started = harness.start_with(StartOpenCodeSessionInput { resume_cursor, require_resume: true, ..harness.input() }).await;
    assert!(started.is_err());
    assert_eq!(harness.fake.find("POST", "/session"), None);
}

/// resume against a 500 PROPAGATES: a blip must never reset a live thread
#[rt::test(paused)]
async fn resume_against_a_500_propagates() {
    let harness = Harness::new();
    // A malformed session id answers 500 in 1.18.5; it must not read as "gone".
    let error = json!({ "name": "UnknownError", "data": { "message": "Unexpected server error." } });
    harness.fake.answer_once("GET /session/not-a-session-id", error, 500);
    rejects(harness.resume(json!({ "schemaVersion": 1, "sessionId": "not-a-session-id" })).await, "500");
    assert_eq!(harness.fake.find("POST", "/session"), None, "no silent new session");
}

/// a cursor carrying unknown extra fields still resumes
#[rt::test(paused)]
async fn cursor_with_unknown_fields_resumes() {
    // Forward-compat: a newer host (or a newer adapter release) may persist more than the two fields this version reads.
    let harness = Harness::new();
    harness.fake.has_session("ses_old", "/repo");
    let cursor = json!({ "schemaVersion": 1, "sessionId": "ses_old", "somethingNewerWrote": { "turnCount": 7 } });
    let session = harness.resume(cursor).await.unwrap();
    assert_eq!(session.session_id(), "ses_old");
    assert_eq!(harness.fake.find("POST", "/session"), None);
}

/// a cursor of the wrong shape means `no resume`, never an error
#[rt::test(paused)]
async fn cursor_of_the_wrong_shape_is_no_resume() {
    let harness = Harness::new();
    harness.fake.has_session("ses_old", "/repo");
    harness.resume(json!({ "schemaVersion": 99, "sessionId": "ses_old" })).await.unwrap();
    assert!(harness.fake.find("POST", "/session").is_some());
}

/// a cwd change forks rather than minting an empty session
#[rt::test(paused)]
async fn cwd_change_forks() {
    let harness = Harness::new();
    harness.fake.has_session("ses_old", "/elsewhere");
    harness.resume(json!({ "schemaVersion": 1, "sessionId": "ses_old" })).await.unwrap();
    assert!(harness.fake.find("POST", "/session/ses_old/fork").is_some());
    assert_eq!(harness.fake.find("POST", "/session"), None);
    // The fork gets the ruleset too.
    assert!(harness.fake.requests.borrow().iter().any(|request| request.method == "PATCH" && request.path.contains("fork")));
}

// --- Turns ---

/// a turn submits prompt_async with a minted id, the system addendum and the variant
#[rt::test(paused)]
async fn turn_submits_prompt_async() {
    let harness = Harness::new();
    let session = harness.start().await;
    let selection = rt::json::from_value(json!({
        "model": "openrouter/google/gemini-2.5-flash-lite",
        "options": [{ "id": "variant", "value": "high" }, { "id": "agent", "value": "build" }]
    }));
    let result = session.send_turn(SendTurnInput { model_selection: Some(selection.unwrap()), ..turn("hello") }).await.unwrap();
    let body = harness.fake.body_of("POST", "/prompt_async");
    assert!(re!(r"^msg_[0-9a-f]{12}[0-9A-Za-z]{14}$").test(body["messageID"].as_str().unwrap()));
    assert_eq!(body["model"], json!({ "providerID": "openrouter", "modelID": "google/gemini-2.5-flash-lite" }));
    assert_eq!(body["variant"], "high");
    assert_eq!(body["agent"], "build");
    let system = body["system"].as_str().expect("the per-turn runtime instructions are sent separately from user text");
    assert!(system.contains(", as openrouter/google/gemini-2.5-flash-lite."));
    assert_eq!(body["parts"], json!([{ "type": "text", "text": "hello" }]));
    // No `reasoningEffort` / `thinking` field is EVER sent.
    assert_eq!((body.get("reasoningEffort"), body.get("thinking")), (None, None));

    let started = harness.first("turn.started");
    assert_eq!(started["turnId"], result.turn_id.as_str());
    assert_eq!(started["payload"]["effort"], "high");
}

/// an xlsx rides as a path line in the text part; a csv is still a native file part
#[rt::test(paused)]
async fn xlsx_rides_as_a_path_line() {
    let harness = Harness::new();
    let session = harness.start().await;
    let attachments =
        vec![AttachmentRef::file("att-x", "q3.xlsx", Some(XLSX.to_owned()), 10), AttachmentRef::file("att-c", "rows.csv", Some("text/csv".to_owned()), 10)];
    session.send_turn(SendTurnInput { attachments, ..turn("compare these") }).await.unwrap();
    let parts = &harness.fake.body_of("POST", "/prompt_async")["parts"];
    assert_eq!(parts.as_array().unwrap().len(), 2);
    assert_eq!(parts[0], json!({ "type": "text", "text": "compare these\n\nAttached files:\n- q3.xlsx: /attachments/att-x" }));
    assert_eq!(parts[1]["type"], "file");
    assert_eq!(parts[1]["filename"], "rows.csv");
    assert_eq!(parts[1]["url"], "file:///attachments/att-c");
}

/// an attachment-only turn with a non-native file no longer throws: the block is the text
#[rt::test(paused)]
async fn attachment_only_turn_sends_the_block() {
    let harness = Harness::new();
    let session = harness.start().await;
    let attachments = vec![AttachmentRef::file("att-x", "q3.xlsx", None, 10)];
    session.send_turn(SendTurnInput { attachments, ..turn("") }).await.unwrap();
    let text = "Attached files:\n- q3.xlsx: /attachments/att-x";
    assert_eq!(harness.fake.body_of("POST", "/prompt_async")["parts"], json!([{ "type": "text", "text": text }]));
}

/// a text file over the native cap rides as a path line, not a file part
#[rt::test(paused)]
async fn oversized_text_file_rides_as_a_path_line() {
    let harness = Harness::new();
    let session = harness.start().await;
    let attachments = vec![AttachmentRef::file("att-big", "huge.log", Some("text/plain".to_owned()), 20 * 1024 * 1024 + 1)];
    session.send_turn(SendTurnInput { attachments, ..turn("read this") }).await.unwrap();
    let text = "read this\n\nAttached files:\n- huge.log: /attachments/att-big";
    assert_eq!(harness.fake.body_of("POST", "/prompt_async")["parts"], json!([{ "type": "text", "text": text }]));
}

/// an attachment whose path cannot be resolved fails the turn instead of vanishing
#[rt::test(paused)]
async fn unresolved_attachment_fails_the_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    let attachments = vec![AttachmentRef::file("att-gone", "q3.xlsx", None, 10)];
    rejects(session.send_turn(SendTurnInput { attachments, ..turn("summarise this") }).await, "removed or expired");
    assert_eq!(harness.fake.find("POST", "/prompt_async"), None, "nothing reached the server");
    assert!(harness.of_type("turn.started").is_empty(), "no turn was opened");
}

/// plan mode rides the `agent` field, per turn
#[rt::test(paused)]
async fn plan_mode_rides_the_agent_field() {
    let harness = Harness::new();
    let session = harness.start().await;
    session.send_turn(SendTurnInput { interaction_mode: InteractionMode::Plan, ..turn("plan it") }).await.unwrap();
    assert_eq!(harness.fake.body_of("POST", "/prompt_async")["agent"], "plan");
}

/// a turn completes on idle, with accumulated usage and cost
#[rt::test(paused)]
async fn turn_completes_on_idle() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = send(&session, "hi").await;
    drive_turn(&harness, &session_id, &harness.fake.last_prompt());
    harness.fake.push(status(&session_id, "idle"));

    let completed = harness.wait_for("turn.completed").await;
    assert_eq!(completed["turnId"], sent);
    assert_eq!(completed["payload"]["state"], "completed");
    let usage = &completed["payload"]["tokenUsage"];
    assert_eq!(usage["usageStatus"], "complete");
    // input + cache.read + cache.write; output + reasoning.
    assert_eq!(usage["inputTokens"], 112);
    assert_eq!(usage["outputTokens"], 6);
    assert_eq!(completed["payload"]["totalCostUsd"], 0.5);
    assert_eq!(rows(&harness.of_type("content.delta"), &["payload.delta"]), ["done"]);
}

/// the premature-idle race still completes the turn (machine 3)
#[rt::test(paused)]
async fn premature_idle_still_completes_the_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    // Idle lands right after `prompt_async` returns and BEFORE any assistant message exists: the exact 30 ms race fixture 10 captured. Machine (3)
    // is what has to notice the turn is really over.
    let sent = send(&session, "hi").await;
    // The user message exists, which is what machine 3 confirms.
    harness.fake.says(&[(&harness.fake.last_prompt(), "user")]);
    harness.fake.push(status(&session_id, "busy"));
    harness.fake.push_all(idles(&session_id));

    let completed = harness.wait_for("turn.completed").await;
    assert_eq!(completed["turnId"], sent);
    assert_eq!(completed["payload"]["state"], "completed");
}

/// a second sendTurn during a live turn STEERS: same turn id, one turn.started
#[rt::test(paused)]
async fn second_send_turn_steers() {
    let harness = Harness::new();
    let session = harness.start().await;
    let first = send(&session, "one").await;
    let second = send(&session, "two").await;
    assert_eq!(second, first, "steering reuses the active turn id");
    assert_eq!(harness.of_type("turn.started").len(), 1, "a steer is neither an error nor a second turn");
    assert_eq!(harness.fake.count("POST", "/prompt_async"), 2);
}

/// a refused submit settles the turn as failed rather than leaving it running
#[rt::test(paused)]
async fn refused_submit_fails_the_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    let error = json!({ "name": "UnknownError", "data": { "message": "nope" } });
    harness.fake.answer_once(format!("POST /session/{}/prompt_async", session.session_id()), error, 500);
    assert!(session.send_turn(turn("hi")).await.is_err());
    assert_eq!(harness.first("turn.completed")["payload"]["state"], "failed");
    assert!(!harness.of_type("runtime.error").is_empty());
}

/// a session.error before the prompt's message is seen ends the turn once, and leaves the session idle for a recycle
#[rt::test(paused)]
async fn failure_before_the_prompts_message_leaves_no_admission() {
    for refused in [false, true] {
        let harness = Harness::new();
        let session = harness.start().await;
        let session_id = session.session_id();
        let submit = harness.fake.hold(format!("POST /session/{session_id}/prompt_async"), move |_| if refused { boom() } else { no_content() });
        let sending = session.send_turn(turn("hi"));
        submit.sent().await;
        let error = json!({ "name": "UnknownError", "data": { "message": "Model not found" } });
        harness.fake.push(frame("session.error", &session_id, json!({ "error": error })));
        harness.wait_for("turn.completed").await;
        submit.answer();
        assert_eq!(sending.await.is_err(), refused);
        assert_eq!(rows(&harness.of_type("turn.completed"), &["payload.errorMessage"]), ["Model not found"]);
        assert!(session.is_idle_for_recycle());
    }
}

// --- Slash commands ---

/// Its command's user message, once the turn that sent it began; the command's body.
async fn command_receipt(harness: &Harness, session_id: &str) -> Value {
    // `session.command` is bounded by the user-message receipt, not a submit cap.
    harness.wait_for("turn.started").await;
    assert_eq!(harness.fake.find("POST", "/prompt_async"), None, "a native command must not go through prompt_async");
    let body = harness.wait_for_request("POST", &format!("/session/{session_id}/command")).await.body.unwrap();
    harness.fake.push(frame("message.updated", session_id, json!({ "info": { "id": body["messageID"], "role": "user" } })));
    body
}

/// a name in `command.list` is dispatched through session.command
#[rt::test(paused)]
async fn listed_command_is_dispatched_natively() {
    let harness = Harness::new();
    harness.fake.commands.replace(vec![json!({ "name": "fixture", "description": "a fixture command", "hints": [] })]);
    let session = harness.start().await;
    let pending = session.send_turn(turn("/fixture hello there"));
    let body = command_receipt(&harness, &session.session_id()).await;
    pending.await.unwrap();
    assert_eq!(body["command"], "fixture");
    assert_eq!(body["arguments"], "hello there");
    // The model is a STRING here, an object on prompt_async. The asymmetry is real.
    assert_eq!(body["model"], "openrouter/google/gemini-2.5-flash-lite");
    assert_eq!(body.get("system"), None, "session.command accepts no system addendum");
}

/// The command's call blocks for the whole generation: only its user message's receipt ends the wait.
#[rt::test(paused)]
async fn command_waits_for_its_receipt() {
    let harness = Harness::new();
    harness.fake.commands.replace(vec![json!({ "name": "fixture" })]);
    let session = harness.start().await;
    let session_id = session.session_id();
    harness.fake.once(format!("POST /session/{session_id}/command"), std::future::pending);
    let pending = session.send_turn(turn("/fixture"));
    harness.wait_for_request("POST", "/command").await;
    next_turn().await;
    assert!(!pending.is_settled());
    command_receipt(&harness, &session_id).await;
    pending.await.unwrap();
}

/// stopping the session while a native command waits for its message ends the turn once, with no error
#[rt::test(paused)]
async fn stop_during_a_commands_submit_ends_the_turn_once() {
    let harness = Harness::new();
    harness.fake.commands.replace(vec![json!({ "name": "fixture" })]);
    let session = harness.start().await;
    harness.fake.once(format!("POST /session/{}/command", session.session_id()), std::future::pending);
    let sending = session.send_turn(turn("/fixture hello"));
    harness.wait_for_request("POST", "/command").await;
    stop(&session, "tab closed").await;
    sending.await.unwrap_err();
    assert_eq!(rows(&harness.of_type("turn.completed"), &["payload.state"]), ["interrupted"]);
    assert!(harness.of_type("runtime.error").is_empty());
}

/// a name that is NOT in `command.list` falls through to an ordinary prompt
#[rt::test(paused)]
async fn unlisted_command_is_a_prompt() {
    let harness = Harness::new();
    harness.fake.commands.replace(vec![json!({ "name": "fixture" })]);
    let session = harness.start().await;
    send(&session, "/definitely-not-a-command hi").await;
    let parts = &harness.fake.body_of("POST", "/prompt_async")["parts"];
    assert_eq!(parts, &json!([{ "type": "text", "text": "/definitely-not-a-command hi" }]));
}

/// a native command with a non-native file carries the path block in its arguments
#[rt::test(paused)]
async fn command_carries_the_path_block() {
    let harness = Harness::new();
    harness.fake.commands.replace(vec![json!({ "name": "fixture", "description": "a fixture command", "hints": [] })]);
    let session = harness.start().await;
    let attachments = vec![AttachmentRef::file("att-x", "q3.xlsx", Some(XLSX.to_owned()), 10)];
    let pending = session.send_turn(SendTurnInput { attachments, ..turn("/fixture hello there") });
    let body = command_receipt(&harness, &session.session_id()).await;
    pending.await.unwrap();
    assert_eq!(body["command"], "fixture");
    // The command match runs on the APPENDED text, so the block rides `$ARGUMENTS`, after the typed arguments, never before them.
    assert_eq!(body["arguments"], "hello there\n\nAttached files:\n- q3.xlsx: /attachments/att-x");
    assert_eq!(body["parts"], json!([]), "a non-native file is never a file part");
}

// --- Approvals and interrupt ordering ---

fn bash_ask(id: &str, session_id: &str, patterns: &[&str]) -> Value {
    asks(json!({ "id": id, "sessionID": session_id, "permission": "bash", "patterns": patterns }))
}

fn answers(answers: Value) -> Map<String, Value> {
    serde_json::from_value(answers).unwrap()
}

/// an approval reply reaches `POST /permission/{id}/reply`, never the SDK trap route
#[rt::test(paused)]
async fn approval_reply_reaches_its_route() {
    let harness = Harness::new();
    let session = harness.start().await;
    send(&session, "run it").await;
    let ask = json!({ "id": "per_1", "sessionID": session.session_id(), "permission": "bash", "patterns": ["echo hi"], "always": ["echo *"] });
    harness.fake.push(asks(ask));
    harness.wait_for("request.opened").await;
    session.respond_to_approval("per_1", ApprovalDecision::AcceptForSession, ApprovalResponseOptions::default()).await.unwrap();
    assert_eq!(harness.fake.body_of("POST", "/permission/per_1/reply"), json!({ "reply": "always" }), "the spec's route is the one that works");
    let trapped = harness.fake.requests.borrow().iter().any(|request| request.path.contains("/permissions/"));
    assert!(!trapped, "the SDK's /session/:id/permissions/:id route must never be used");
    assert_eq!(harness.wait_for("request.resolved").await["payload"]["decision"], "acceptForSession");
}

/// a redirecting decline rejects WITH the redirect message; a plain decline rejects bare
#[rt::test(paused)]
async fn redirecting_decline_carries_its_message() {
    for redirect in [true, false] {
        let harness = Harness::new();
        let session = harness.start().await;
        send(&session, "run it").await;
        harness.fake.push(bash_ask("per_1", &session.session_id(), &["rm -rf x"]));
        harness.wait_for("request.opened").await;
        let options = ApprovalResponseOptions { redirect: redirect.then_some(true), feedback: None };
        session.respond_to_approval("per_1", ApprovalDecision::Decline, options).await.unwrap();
        let expected = if redirect { json!({ "reply": "reject", "message": APPROVAL_REDIRECT_MESSAGE }) } else { json!({ "reply": "reject" }) };
        assert_eq!(harness.fake.body_of("POST", "/permission/per_1/reply"), expected);
        assert_eq!(harness.wait_for("request.resolved").await["payload"]["decision"], "decline");
        stop(&session, "test").await;
    }
}

/// a child session's permission names its subagent, and a decline with the user's words rejects with them
#[rt::test(paused)]
async fn child_permission_names_its_subagent() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    send(&session, "delegate it").await;
    announce_child(&harness, &session_id, "digging (@explore subagent)");
    harness.wait_for("task.started").await;
    harness.fake.push(bash_ask("per_child", "ses_child", &["rm -rf build"]));
    let opened = harness.wait_for("request.opened").await;
    assert_eq!(opened["payload"]["requestingAgentId"], "ses_child");
    let options = ApprovalResponseOptions { redirect: Some(true), feedback: Some(" keep build/, clean dist/ ".to_owned()) };
    session.respond_to_approval("per_child", ApprovalDecision::Decline, options).await.unwrap();
    let expected = json!({ "reply": "reject", "message": "keep build/, clean dist/" });
    assert_eq!(harness.fake.body_of("POST", "/permission/per_child/reply"), expected);

    // The parent's own permission names nobody.
    harness.fake.push(bash_ask("per_parent", &session_id, &["ls"]));
    let parent = harness.wait_for_where("request.opened", |event| event["requestId"] == "per_parent").await;
    assert_eq!(parent["payload"].get("requestingAgentId"), None);
}

/// interrupt is turn-scoped: a Stop on a settled turn cannot kill the next one
#[rt::test(paused)]
async fn interrupt_is_turn_scoped() {
    let harness = Harness::new();
    let session = harness.start().await;
    send(&session, "hi").await;
    session.interrupt_turn(Some("opencode-turn-does-not-exist")).await.unwrap();
    assert_eq!(harness.fake.find("POST", "/abort"), None, "a stale Stop is a no-op");
}

/// a question is answered on its reply route and dismissed on its reject route
#[rt::test(paused)]
async fn question_is_answered_or_dismissed() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    send(&session, "ask me").await;
    let question = json!({ "question": "Which colour?", "header": "Colour Preference", "options": [{ "label": "Red" }, { "label": "Blue" }] });
    harness.fake.push(questions(json!({ "id": "que_1", "sessionID": session_id, "questions": [question] })));
    let asked = harness.wait_for("user-input.requested").await;
    assert_eq!(asked["payload"]["questions"][0]["id"], "question-0-colour-preference");
    session.respond_to_user_input("que_1", answers(json!({ "question-0-colour-preference": "Red" }))).await.unwrap();
    assert_eq!(harness.fake.body_of("POST", "/question/que_1/reply"), json!({ "answers": [["Red"]] }));

    let again = json!({ "question": "Again?", "header": "Again", "options": [] });
    harness.fake.push(questions(json!({ "id": "que_2", "sessionID": session_id, "questions": [again] })));
    harness.wait_for_where("user-input.requested", |event| event["requestId"] == "que_2").await;
    session.respond_to_user_input("que_2", Map::new()).await.unwrap();
    assert!(harness.fake.find("POST", "/question/que_2/reject").is_some());
}

// --- Compaction, rollback, death ---

/// compaction is REFUSED while a turn runs: the server has no such backstop
#[rt::test(paused)]
async fn compaction_is_refused_while_a_turn_runs() {
    let harness = Harness::new();
    let session = harness.start().await;
    send(&session, "hi").await;
    rejects(session.compact().await, "cannot compact while a turn is running");
    assert_eq!(harness.fake.find("POST", "/summarize"), None);
}

/// compaction on an idle session posts summarize with auto:false
#[rt::test(paused)]
async fn compaction_posts_summarize() {
    let harness = Harness::new();
    let session = harness.start().await;
    session.compact().await.unwrap();
    let expected = json!({ "providerID": "openrouter", "modelID": "google/gemini-2.5-flash-lite", "auto": false });
    assert_eq!(harness.fake.body_of("POST", "/summarize"), expected);
}

/// rollback forks, verifies the boundary count, re-applies the ruleset and re-points
#[rt::test(paused)]
async fn rollback_forks_and_repoints() {
    let harness = Harness::new();
    let session = harness.start().await;
    harness.fake.says(&[("m1", "user"), ("m2", "assistant"), ("m3", "user"), ("m4", "assistant")]);
    // Rewinding one turn removes m3/m4, so the fork must keep exactly m1+m2.
    harness.fake.fork_messages.replace(vec![message("f1", "user"), message("f2", "assistant")]);
    let before = session.session_id();
    session.rollback_thread(cut("m4", &["m2"])).await.unwrap();
    assert_ne!(session.session_id(), before, "the fork becomes the thread's session");
    assert_eq!(session.resume_cursor().session_id, session.session_id());
    assert_eq!(harness.fake.body_of("POST", &format!("/session/{before}/fork"))["messageID"], "m3");
    let ruled = harness.fake.requests.borrow().iter().any(|request| request.method == "PATCH" && request.path.contains("ses_fork"));
    assert!(ruled, "the fork gets the ruleset");
    assert!(!harness.of_type("thread.started").is_empty());
}

/// rollback refuses when the fork did not preserve the boundary
#[rt::test(paused)]
async fn rollback_refuses_a_fork_that_moved_the_boundary() {
    let harness = Harness::new();
    let session = harness.start().await;
    harness.fake.says(&[("m1", "user"), ("m2", "assistant"), ("m3", "user"), ("m4", "assistant")]);
    harness.fake.fork_messages.replace(vec![message("f1", "user")]);
    let before = session.session_id();
    rejects(session.rollback_thread(cut("m4", &["m2"])).await, "did not preserve the requested rewind");
    assert_eq!(session.session_id(), before, "a failed rollback must not re-point the thread");
    let requests = harness.fake.requests.borrow();
    let of_fork = re!(r"^\/session\/(ses_fork_[^/]+)\/message$");
    let forked = requests.iter().find_map(|request| Some(of_fork.exec(&request.path)?.get(1)?.to_owned())).unwrap();
    let deleted: Vec<String> = requests.iter().filter(|request| request.method == "DELETE").map(|request| request.path.clone()).collect();
    assert_eq!(deleted, [format!("/session/{forked}")], "the unusable fork is deleted, never the thread's own session");
}

/// Three exchanges as OpenCode stores them: each prompt, then its answer.
fn three_exchanges(harness: &Harness) {
    harness.fake.says(&[
        ("msg_p1", "user"),
        ("msg_a1", "assistant"),
        ("msg_p2", "user"),
        ("msg_a2", "assistant"),
        ("msg_p3", "user"),
        ("msg_a3", "assistant"),
    ]);
}

/// The host drops one turn, `first_removed`.
fn cut(first_removed: &str, retained: &[&str]) -> RollbackTarget {
    RollbackTarget {
        first_removed_turn_id: first_removed.to_owned(),
        dropped_turn_ids: vec![first_removed.to_owned()],
        retained_turn_ids: retained.iter().map(|id| (*id).to_owned()).collect(),
    }
}

/// rollback by turn ID forks at the NAMED turn's prompt, wherever a count would point
#[rt::test(paused)]
async fn rollback_forks_at_the_named_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    harness.fake.faithful_forks.set(true);
    // A replayed turn is named by its assistant message (`to_thread_snapshot`). The host drops ONE turn, but a third exchange it never saw
    // (the session went on elsewhere) would put a count-based cut at msg_p3.
    three_exchanges(&harness);
    let before = session.session_id();
    session.rollback_thread(cut("msg_a2", &["msg_a1"])).await.unwrap();
    let fork = harness.fake.body_of("POST", &format!("/session/{before}/fork"));
    assert_eq!(fork["messageID"], "msg_p2", "the fork lands on the prompt that opens the named turn");
    assert_ne!(session.session_id(), before, "the fork becomes the thread's session");
    let kept = rows(&harness.fake.messages_of(&session.session_id()), &["info.role"]);
    assert_eq!(kept, ["user", "assistant"], "exactly the first exchange survives");
}

/// a live turn is named by the prompt that opened it, so a rewind finds it again
#[rt::test(paused)]
async fn live_turn_is_named_by_its_prompt() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = send(&session, "hi").await;
    let prompt_id = harness.fake.last_prompt();
    assert_eq!(sent, prompt_id, "the turn id IS the OpenCode id of its opening prompt");
    assert_eq!(harness.first("turn.started")["turnId"], prompt_id);
    drive_turn(&harness, &session_id, &prompt_id);
    harness.fake.push(status(&session_id, "idle"));
    harness.wait_for("turn.completed").await;

    // A turn that ran tools wrote several assistant messages; its id still names the one prompt that opened it.
    harness.fake.faithful_forks.set(true);
    harness.fake.says(&[("msg_p0", "user"), ("msg_a0", "assistant"), (&prompt_id, "user"), ("msg_step_1", "assistant"), ("msg_step_2", "assistant")]);
    session.rollback_thread(cut(&sent, &["msg_a0"])).await.unwrap();
    assert_eq!(harness.fake.body_of("POST", &format!("/session/{session_id}/fork"))["messageID"], prompt_id);
    assert_ne!(session.session_id(), session_id);
}

/// rollback refuses a turn ID the session no longer holds, before forking anything
#[rt::test(paused)]
async fn rollback_refuses_an_unknown_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    three_exchanges(&harness);
    let (before, requests_before) = (session.session_id(), harness.fake.requests.borrow().len());
    // Shaped like the ids live turns carried before they were named by their prompt: nothing in OpenCode answers to it.
    let target = cut("opencode-turn-uuid-7", &["msg_a1", "msg_a2"]);
    rejects(session.rollback_thread(target).await, "opencode: the turn to rewind to is no longer in this session");
    let written: Vec<_> = harness.fake.requests.borrow()[requests_before..].iter().filter(|request| request.method != "GET").cloned().collect();
    assert_eq!(written, [], "no fork and no ruleset patch: an unresolvable id is never a count-based guess");
    assert_eq!(session.session_id(), before, "a refused rollback must not re-point the thread");
}

/// a rewind after reopening the chat still finds the original turn ids
#[rt::test(paused)]
async fn rewind_after_reopening_finds_the_turns() {
    let harness = Harness::new();
    harness.fake.faithful_forks.set(true);
    three_exchanges(&harness);
    let session = harness.start().await;
    session.rollback_thread(cut("msg_p3", &["msg_p1", "msg_p2"])).await.unwrap();
    let resume_cursor = session.session().resume_cursor;
    let expected = session.fork_source(Some("msg_p2"));
    stop(&session, "stop").await;

    let input = StartOpenCodeSessionInput { resume_cursor, require_resume: true, ..harness.input() };
    let resumed = harness.start_with(input).await.unwrap();
    assert_eq!(resumed.fork_source(Some("msg_p2")), expected);
    resumed.rollback_thread(cut("msg_p2", &["msg_p1"])).await.unwrap();
    assert_eq!(harness.fake.messages_of(&resumed.session_id()).len(), 2);
}

/// a second rewind finds a turn the first one kept, under the fork's re-minted ids
#[rt::test(paused)]
async fn second_rewind_translates_the_kept_ids() {
    let harness = Harness::new();
    let session = harness.start().await;
    harness.fake.faithful_forks.set(true);
    three_exchanges(&harness);

    // Rewind 1 drops the third exchange; the fork re-mints every id it keeps.
    session.rollback_thread(cut("msg_p3", &["msg_p1", "msg_p2"])).await.unwrap();
    let first_fork = session.session_id();
    let kept = harness.fake.messages_of(&first_fork);
    assert_eq!(kept.len(), 4);
    assert!(kept.iter().all(|entry| !entry["info"]["id"].as_str().unwrap().starts_with("msg_")), "no pre-fork id survives the fork");

    // Rewind 2 names msg_p2 as the fold still knows it.
    session.rollback_thread(cut("msg_p2", &["msg_p1"])).await.unwrap();
    let second = harness.fake.body_of("POST", &format!("/session/{first_fork}/fork"));
    assert_eq!(second["messageID"], kept[2]["info"]["id"], "translated to the first fork's spelling of msg_p2");
    assert_eq!(harness.fake.messages_of(&session.session_id()).len(), 2, "one exchange left");

    // A turn a rewind already cut stays cut.
    let third = session.session_id();
    rejects(session.rollback_thread(cut("msg_p3", &["msg_p1"])).await, "opencode: the turn to rewind to is no longer in this session");
    assert_eq!(session.session_id(), third);
}

/// a live subagent is closed `stopped` before session.exited
#[rt::test(paused)]
async fn live_subagent_is_closed_before_the_exit() {
    let harness = Harness::new();
    let session = harness.start().await;
    send(&session, "delegate it").await;
    // The child announces itself with a parentID this thread owns.
    announce_child(&harness, &session.session_id(), "digging (@explore subagent)");
    assert_eq!(harness.wait_for("task.started").await["payload"]["taskId"], "ses_child");
    assert!(session.has_live_subagents());

    stop(&session, "tab closed").await;

    let completed = harness.of_type("task.completed");
    assert_eq!(rows(&completed, &["payload.status"]), ["stopped"]);
    assert!(harness.last_of("task.completed") < harness.last_of("session.exited"), "a subagent row must never outlive the process that ran it");
    assert!(!session.has_live_subagents());
}

/// a child session's question rides no turn, and so does its answer; the parent's own ride its turn
#[rt::test(paused)]
async fn child_question_rides_no_turn() {
    // Codex's and Grok's `questionTurnId` rule: a turn's end dismisses every question on it in the log only (`settle_stranded_questions`), and a
    // background child outlives the parent's turn: riding it, the child's card was swept at the parent's turn end while the child still waited on it.
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = send(&session, "delegate it").await;
    announce_child(&harness, &session_id, "digging (@explore subagent)");
    harness.wait_for("task.started").await;
    let question = json!({ "question": "Which file?", "header": "File", "options": [{ "label": "a.ts" }] });
    harness.fake.push(questions(json!({ "id": "que_child", "sessionID": "ses_child", "questions": [question] })));
    let question = json!({ "question": "Proceed?", "header": "Proceed", "options": [{ "label": "Yes" }] });
    harness.fake.push(questions(json!({ "id": "que_parent", "sessionID": session_id, "questions": [question] })));
    let child = harness.wait_for_where("user-input.requested", |event| event["requestId"] == "que_child").await;
    let parent = harness.wait_for_where("user-input.requested", |event| event["requestId"] == "que_parent").await;
    assert_eq!(child.get("turnId"), None, "the child's question rides no turn");
    assert_eq!(parent["turnId"], sent, "the parent's own question rides its turn");

    session.respond_to_user_input("que_child", answers(json!({ "question-0-file": "a.ts" }))).await.unwrap();
    session.respond_to_user_input("que_parent", answers(json!({ "question-0-proceed": "Yes" }))).await.unwrap();
    assert_eq!(rows(&harness.for_request("user-input.resolved", "que_child"), &["turnId"]), ["undefined"], "its answer rides the same: none");
    assert_eq!(harness.for_request("user-input.resolved", "que_parent")[0]["turnId"], sent);
}

/// interrupting a turn closes its subagents too
#[rt::test(paused)]
async fn interrupt_closes_subagents() {
    let harness = Harness::new();
    let session = harness.start().await;
    let sent = send(&session, "delegate it").await;
    announce_child(&harness, &session.session_id(), "digging (@explore subagent)");
    harness.wait_for("task.started").await;
    session.interrupt_turn(Some(&sent)).await.unwrap();
    assert_eq!(harness.first("task.completed")["payload"]["status"], "stopped");
    assert!(harness.last_of("task.completed") < harness.last_of("turn.aborted"));
}

/// an interrupt with NO active turn still stops all background work
#[rt::test(paused)]
async fn interrupt_without_a_turn_stops_background_work() {
    // Stop is addressed to the SESSION: the client omits `turnId` when the session is not `running`. Every roster row must close, or the
    // background liveness never drops to null.
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = send(&session, "delegate it").await;
    announce_child(&harness, &session_id, "watching (@explore subagent)");
    harness.wait_for("task.started").await;

    // The turn settles on its own; the subagent keeps running.
    drive_turn(&harness, &session_id, &sent);
    harness.fake.push(status(&session_id, "idle"));
    harness.wait_for("turn.completed").await;
    assert!(session.has_live_subagents(), "the subagent outlived the turn");

    let before = harness.fake.requests.borrow().len();
    // Exactly what the client sends when the session is not running: no turnId.
    session.interrupt_turn(None).await.unwrap();

    assert!(!session.has_live_subagents(), "background work must be stopped");
    assert_eq!(rows(&harness.of_type("task.completed"), &["payload.taskId", "payload.status"]), ["ses_child:stopped"]);
    // It really reached the provider, not just the local roster.
    assert!(!harness.fake.paths_after(before, "POST", "/abort").is_empty(), "the session abort is still issued");
}

/// a session-scoped interrupt with nothing live is a clean no-op
#[rt::test(paused)]
async fn interrupt_with_nothing_live_is_a_no_op() {
    let harness = Harness::new();
    let session = harness.start().await;
    session.interrupt_turn(None).await.unwrap();
    assert!(!session.has_live_subagents());
    assert!(harness.of_type("turn.aborted").is_empty());
    assert!(harness.of_type("task.completed").is_empty());
}

/// stop is idempotent and emits exactly one session.exited
#[rt::test(paused)]
async fn stop_is_idempotent() {
    let harness = Harness::new();
    let session = harness.start().await;
    stop(&session, "a").await;
    stop(&session, "b").await;
    let exits = harness.of_type("session.exited");
    assert_eq!(exits.len(), 1);
    assert_eq!(exits[0]["payload"], json!({ "reason": "a", "recoverable": true, "exitKind": "graceful" }));
    assert_eq!((harness.released.get(), harness.closed.get()), (1, 1));
    // The pump, the watchers and the judges let go of it.
    rt::time::advance(60_000).await;
    assert_eq!(Rc::strong_count(&session), 1);
}

// --- A background answer wakes the parent (fixtures README observation 27) ---

/// The parent at rest, then a background answer woken into its reply: the turn opened, the reply streaming.
async fn woken_mid_reply(harness: &Harness) -> (Session, String) {
    let session = harness.start().await;
    let session_id = session.session_id();
    let reply = first_reply(&session_id);
    harness.fake.push_all([first_answer(&session_id), reply.begins, reply.streams].concat());
    harness.wait_for("content.delta").await;
    assert_eq!(harness.turns_of("turn.started"), [FIRST], "the reply opened a turn, named by the prompt it answers");
    (session, session_id)
}

fn running(turn: &str) -> (String, Option<String>) {
    ("running".to_owned(), Some(turn.to_owned()))
}

fn ready() -> (String, Option<String>) {
    ("ready".to_owned(), None)
}

/// a background answer wakes the parent: its reply runs as a turn named by the injected prompt, and the run's idle settles it
#[rt::test(paused)]
async fn background_answer_wakes_the_parent() {
    let harness = Harness::new();
    let (session, session_id) = woken_mid_reply(&harness).await;
    let order = harness.types();
    let at = |kind: &str| order.iter().position(|other| other == kind);
    assert!(at("turn.started") < at("content.delta"), "the turn opens before any row of the reply");
    assert_eq!(reads(&session), running(FIRST), "the session reads running while the reply streams");

    harness.fake.push_all([first_reply(&session_id).ends, settles(&session_id)].concat());
    let completed = harness.wait_for("turn.completed").await;
    assert_eq!(completed["turnId"], FIRST);
    assert_eq!(completed["payload"]["state"], "completed");
    // input + cache.read + cache.write; output + reasoning: the reply's own step.
    let usage = &completed["payload"]["tokenUsage"];
    assert_eq!(usage["usageStatus"], "complete");
    assert_eq!(usage["inputTokens"], 1_346 + 42_514);
    assert_eq!(usage["outputTokens"], 13 + 77);
    for kind in ["content.delta", "item.completed", "thread.token-usage.updated"] {
        assert!(harness.turns_of(kind).iter().all(|turn| turn == FIRST), "{kind} rides the woken turn");
    }
    assert_eq!(reads(&session), ready());
}

/// a session.error during the woken reply fails its turn, as it fails any
#[rt::test(paused)]
async fn session_error_fails_the_woken_turn() {
    let harness = Harness::new();
    let (_session, session_id) = woken_mid_reply(&harness).await;
    let error = json!({ "name": "UnknownError", "data": { "message": "Rate limit exceeded" } });
    harness.fake.push(frame("session.error", &session_id, json!({ "error": error })));
    let completed = harness.wait_for("turn.completed").await;
    let fields = ["turnId", "payload.state", "payload.errorMessage"];
    assert_eq!(rows(&[completed], &fields), ["msg_injected:failed:Rate limit exceeded"]);
}

/// the user's message during the woken reply steers it: one turn, which the run's idle ends
#[rt::test(paused)]
async fn user_message_steers_the_woken_reply() {
    let harness = Harness::new();
    let (session, session_id) = woken_mid_reply(&harness).await;
    assert_eq!(send(&session, "check b.ts too").await, FIRST, "the server queues it into the same run");
    let message_id = harness.fake.last_prompt();
    // Its user message, then, after the first reply ends, the reply to it, in the same run.
    harness.fake.push(user_message(&session_id, &message_id));
    harness.fake.push_all(first_reply(&session_id).ends);
    let second = reply(&session_id, &message_id, "msg_steered", "b.ts is there too.");
    harness.fake.push_all([second.begins, second.streams, second.ends, settles(&session_id)].concat());

    let completed = harness.wait_for("turn.completed").await;
    assert_eq!(completed["turnId"], FIRST);
    assert_eq!(completed["payload"]["state"], "completed");
    assert_eq!(harness.turns_of("turn.started"), [FIRST]);
    assert_eq!(completed["payload"]["tokenUsage"]["inputTokens"], 2 * (1_346 + 42_514), "both replies' steps are the turn's");
    assert_eq!(harness.turns_of("content.delta").iter().filter(|turn| *turn == FIRST).count(), 2);
}

/// a second answer that arrives while the woken reply runs joins its turn: one turn, one completion
#[rt::test(paused)]
async fn second_answer_joins_the_woken_turn() {
    let harness = Harness::new();
    let (_session, session_id) = woken_mid_reply(&harness).await;
    let second = reply(&session_id, "msg_injected_2", "msg_woken_2", "And a.ts.");
    let answered = injected(&session_id, "msg_injected_2", "ses_child_2", "Found a.ts.", None);
    let first_ends = first_reply(&session_id).ends;
    harness.fake.push_all([answered, first_ends, second.begins, second.streams, second.ends, settles(&session_id)].concat());
    let completed = harness.wait_for("turn.completed").await;
    assert_eq!(completed["turnId"], FIRST);
    assert_eq!(harness.turns_of("turn.started"), [FIRST]);
    assert_eq!(harness.of_type("turn.completed").len(), 1);
    assert_eq!(completed["payload"]["tokenUsage"]["inputTokens"], 2 * (1_346 + 42_514));
}

/// a Stop during the woken reply aborts its turn, and what the aborted run still sends opens nothing
#[rt::test(paused)]
async fn stop_during_the_woken_reply_aborts_it() {
    let harness = Harness::new();
    let (session, session_id) = woken_mid_reply(&harness).await;
    session.interrupt_turn(Some(FIRST)).await.unwrap();
    assert_eq!(harness.first("turn.aborted")["turnId"], FIRST);
    assert!(harness.fake.find("POST", &format!("/session/{session_id}/abort")).is_some(), "the run is aborted provider-side");
    assert_eq!(reads(&session), ready());

    // The aborted reply's own end, then a reply to another prompt the server wrote: nothing reopens.
    harness.fake.push_all(first_reply(&session_id).ends);
    harness.fake.push_all(reply(&session_id, "msg_late_answer", "msg_late", "late").begins);
    harness.drained_with(&session_id, "after the stop").await;
    assert_eq!(harness.turns_of("turn.started"), [FIRST]);
    assert_eq!(reads(&session).1, None);
}

/// a Stop's leftovers end once a later turn fails: a background answer after it still wakes the parent into a turn
#[rt::test(paused)]
async fn answer_after_a_failed_turn_still_wakes_the_parent() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    // A turn the user stops…
    let stopped = send(&session, "one").await;
    session.interrupt_turn(Some(&stopped)).await.unwrap();
    // …then a later one that launches a background task and fails: a rate limit.
    let failing = send(&session, "two").await;
    harness.fake.push_all(run_begins(&session_id, &failing));
    let info = json!({ "id": "msg_two", "role": "assistant", "parentID": failing, "sessionID": session_id });
    harness.fake.push(frame("message.updated", &session_id, json!({ "info": info })));
    harness.fake.push(rate_limited(&session_id));
    assert_eq!(harness.wait_for_end(&failing).await["payload"]["state"], "failed");

    // The job outlives the failed turn, and its answer wakes the parent.
    harness.fake.push_all(first_run(&session_id));
    harness.drained_with(&session_id, "after the wake").await;
    let woken: Vec<String> = harness.turn_ends(0).into_iter().filter(|end| end.starts_with(FIRST)).collect();
    assert_eq!(woken, ["msg_injected:completed"], "the woken reply ran as a turn, and settled");
    assert!(harness.turns_of("content.delta").iter().any(|turn| turn == FIRST), "the woken reply is written, on its own turn");
}

/// A turn that launched children, then failed on a rate limit: its user message, its run, the launches, the provider's error.
async fn turn_fails_after_launching(harness: &Harness, session: &Session, launch: Launch<'_>) {
    let session_id = session.session_id();
    let sent = send(session, "delegate it").await;
    harness.fake.push_all(run_begins(&session_id, &sent));
    let info = json!({ "id": "msg_delegating", "role": "assistant", "parentID": sent, "sessionID": session_id });
    harness.fake.push(frame("message.updated", &session_id, json!({ "info": info })));
    harness.fake.push_all(launched(&session_id, launch));
    harness.wait_for_where("task.started", |event| event["agentId"] == launch.child_id).await;
    harness.fake.push(rate_limited(&session_id));
    harness.wait_for_end(&sent).await;
}

/// Rewind the thread past `turn_id`, the turn its session's first prompt opened: the fork keeps nothing before it. `ses_bg` is what
/// `GET …/children` answers for the source session.
async fn rewind_past(harness: &Harness, session: &Session, turn_id: &str) {
    harness.fake.faithful_forks.set(true);
    harness.fake.says(&[(turn_id, "user"), ("msg_turn_reply", "assistant")]);
    harness.fake.has_child("ses_bg");
    session.rollback_thread(cut(turn_id, &[])).await.unwrap();
}

/// The log once the host appends the rewind's `thread.reverted` (keeping the first `turn_count` turns), folded in both orders it can land in against
/// the rewind's own rows: after them, or before them (the host appends it once `rollback_thread` resolved, while the adapter's rows still reach the log
/// through ingestion).
fn folds_after_revert(before: &[DomainEvent], after: &[DomainEvent], turn_count: i64) -> [ThreadFoldState; 2] {
    let reverted = |seq: usize| {
        let base = DomainEventBase {
            seq: seq as i64,
            event_id: "reverted".to_owned(),
            thread_id: "thread-1".to_owned(),
            occurred_at: "2026-09-21T11:00:00.000Z".to_owned(),
            ..Default::default()
        };
        DomainEvent::new(base, ThreadRevertedPayload { turn_count, origin: rt::Origin::new() })
    };
    let fold = |log: Vec<DomainEvent>| log.iter().fold(create_empty_thread_state(), apply_domain_event);
    let mut revert_last = after.to_vec();
    revert_last.push(reverted(after.len() + 1));
    let mut revert_first = before.to_vec();
    revert_first.push(reverted(before.len() + 1));
    for event in &after[before.len()..] {
        let mut event = event.clone();
        event.seq = revert_first.len() as i64 + 1;
        revert_first.push(event);
    }
    [fold(revert_last), fold(revert_first)]
}

/// [`folds_after_revert`]'s rosters, the revert keeping no turn.
fn rosters_after_revert(before: &[DomainEvent], after: &[DomainEvent]) -> [Vec<String>; 2] {
    folds_after_revert(before, after, 0).map(|fold| fold.roster.iter().map(|row| format!("{}:{}", row.id, row.status.as_str())).collect())
}

/// A call's rows, keyed as the timeline keys them (`tool:<turn>:<id>`), each with whether a completion closed it.
fn call_rows_in(fold: &ThreadFoldState) -> IndexMap<String, bool> {
    let mut rows = IndexMap::new();
    for activity in fold.activities.iter() {
        if !activity.activity_kind.starts_with("tool.") || activity.activity_kind == "tool.output" {
            continue;
        }
        let Some(tool_use_id) = activity.payload.get("toolUseId").and_then(Value::as_str) else { continue };
        let key = format!("tool:{}:{tool_use_id}", activity.turn_id.as_deref().unwrap_or("no-turn"));
        *rows.entry(key).or_insert(false) |= activity.activity_kind == "tool.completed";
    }
    rows
}

/// Every event after `from` that names `agent_id` as its task or its owner.
fn rows_of_agent(harness: &Harness, from: usize, agent_id: &str) -> Vec<Value> {
    harness.values(from).into_iter().filter(|event| event["agentId"] == agent_id || event["payload"]["taskId"] == agent_id).collect()
}

/// The ends of calls and tasks from `from` on.
fn call_and_task_ends(harness: &Harness, from: usize) -> Vec<Value> {
    harness.values(from).into_iter().filter(|event| event["type"] == "item.completed" || event["type"] == "task.completed").collect()
}

const INTERRUPTED: [[&str; 1]; 2] = [["ses_bg:interrupted"]; 2];

/// a rewind ends a relaunched child the fork leaves behind: aborted, its call and then its run closed, and nothing of it comes back
#[rt::test(paused)]
async fn rewind_ends_a_relaunched_child() {
    // Probe PY: a child a Stop closed and the server's word relaunched (its relaunch start rides no turn, so no rewind drops it), then a rewind past the
    // turn that launched it.
    let harness = Harness::new();
    harness.fake.runs(&["ses_bg"]);
    let (session, session_id) = stopped_with_child(&harness).await;
    let launch_turn = harness.first("turn.started")["turnId"].as_str().unwrap().to_owned();
    let revival = harness.next_start_of("ses_bg");
    harness.fake.push_all(child_streams("ses_bg", "a.ts"));
    harness.fake.push(child_call("ses_bg"));
    assert_eq!(revival.await.get("turnId"), None, "relaunched between turns");
    harness.drained_with(&session_id, "after the relaunch").await;
    assert_eq!(harness.liveness(), Some("working"));

    let host = create_host_ingestion();
    host.ingest(&harness.events(0)).await.unwrap();
    let (before, fed, requests_before) = (host.log(), harness.mark(), harness.fake.requests.borrow().len());
    // The child's abort ends its run on the server, which says so on the stream: by then a session the thread has left.
    let (world, thread) = (harness.clone(), session.clone());
    harness.fake.once("POST /session/ses_bg/abort", move || async move {
        world.fake.push_all([abort_error("ses_bg"), child_call_cut("ses_bg")]);
        world.fake.push_all(settles("ses_bg"));
        world.drained_with(&thread.session_id(), "as the child's abort answers").await;
        answer(json!(true), 200)
    });
    rewind_past(&harness, &session, &launch_turn).await;
    let rewound = harness.events(fed);

    let ends = call_and_task_ends(&harness, fed);
    assert_eq!(rows(&ends[..1], &["itemId", "payload.status", "payload.detail"]), ["call_child_ls:failed:Stopped by a rewind."], "its open call first");
    assert_eq!(rows(&ends[1..], &["payload.taskId", "payload.status", "payload.summary"]), ["ses_bg:stopped:Stopped by a rewind."], "then its run");
    assert_eq!(
        harness.fake.paths_after(requests_before, "POST", "/abort"),
        [format!("/session/{session_id}/abort"), "/session/ses_bg/abort".to_owned()],
        "the source session, then every child, aborted on the server"
    );
    assert_eq!(harness.liveness(), None, "the drain is released");
    host.ingest(&rewound).await.unwrap();
    assert_eq!(rosters_after_revert(&before, &host.log()), INTERRUPTED, "stopped, whichever of the host's revert and the rewind's rows lands first");

    // Nothing of it comes back: a later Stop closes nothing, and its own end, late, is a frame of a session the thread left behind.
    let after = harness.mark();
    session.interrupt_turn(None).await.unwrap();
    harness.fake.push_all(settles("ses_bg"));
    harness.drained_with(&session.session_id(), "after its late end").await;
    assert_eq!(rows_of_agent(&harness, after, "ses_bg"), NOTHING);
    assert_eq!(harness.liveness(), None);
}

/// a rewind closes a left-behind child's calls on the turns it keeps only: a call whose rows ride a removed turn goes with them, and leaves no lone
/// closer
#[rt::test(paused)]
async fn rewind_closes_calls_on_the_kept_turns_only() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let turn_of = async |input: &str, frames: Vec<Value>| {
        let sent = send(&session, input).await;
        harness.fake.push_all([run_begins(&session_id, &sent), frames, idles(&session_id)].concat());
        harness.wait_for_end(&sent).await;
        sent
    };
    // The first turn launches a background child, whose calls A and D run in it; the second turn, the one the rewind removes, sees its call B, and D
    // again; between turns, its call C.
    let calls = vec![child_call_named("ses_bg", "call_a"), child_call_named("ses_bg", "call_d")];
    let kept = turn_of("delegate it", [launched(&session_id, BACKGROUND), calls].concat()).await;
    let removed = turn_of("go on", vec![child_call_named("ses_bg", "call_b"), child_call_named("ses_bg", "call_d")]).await;
    harness.fake.push(child_call_named("ses_bg", "call_c"));
    harness.drained_with(&session_id, "between turns").await;

    let host = create_host_ingestion();
    host.ingest(&harness.events(0)).await.unwrap();
    let (before, fed) = (host.log(), harness.mark());
    harness.fake.faithful_forks.set(true);
    harness.fake.says(&[(&kept, "user"), ("msg_kept_reply", "assistant"), (&removed, "user"), ("msg_removed_reply", "assistant")]);
    harness.fake.has_child("ses_bg");
    session.rollback_thread(cut(&removed, &[&kept])).await.unwrap();
    let mut closed = rows(&harness.of_type_from(fed, "item.completed"), &["itemId", "turnId"]);
    closed.sort();
    assert_eq!(
        closed,
        [format!("call_a:{kept}"), "call_c:undefined".to_owned(), format!("call_d:{kept}")],
        "B's only rows ride the removed turn: no closer; D's newest kept row is the kept turn's"
    );
    assert_eq!(harness.task_ends(fed), ["ses_bg:stopped:Stopped by a rewind."]);

    // Folded with the host's revert, whichever lands first: no call of the child is left open, and nothing of B remains.
    host.ingest(&harness.events(fed)).await.unwrap();
    for fold in folds_after_revert(&before, &host.log(), 1) {
        let rows = call_rows_in(&fold);
        assert!(rows.values().all(|closed| *closed), "no open call: {rows:?}");
        assert!(!rows.keys().any(|key| key.ends_with(":call_b")), "no lone closer: {rows:?}");
        assert_eq!(fold.roster.iter().find(|row| row.id == "ses_bg").unwrap().status.as_str(), "interrupted");
    }
}

/// a rewind ends a background child still running between turns: aborted, closed, and the drain released
#[rt::test(paused)]
async fn rewind_ends_a_running_background_child() {
    // Probe PR: no Stop at all: a child launched in the background outlives its turn, and the thread is rewound while it works.
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = send(&session, "delegate it").await;
    harness.fake.push_all([run_begins(&session_id, &sent), launched(&session_id, BACKGROUND), idles(&session_id)].concat());
    harness.wait_for_end(&sent).await;
    // One call finished, one still running.
    let mut finished = child_call_named("ses_bg", "call_child_done");
    finished["properties"]["part"]["id"] = "prt_child_done".into();
    finished["properties"]["part"]["state"] = json!({
        "status": "completed", "title": "pwd", "input": { "command": "pwd" }, "output": "/repo\n", "metadata": { "output": "/repo\n" },
        "time": { "start": 1, "end": 2 }
    });
    harness.fake.push_all([status("ses_bg", "busy"), finished, child_call("ses_bg")]);
    harness.drained_with(&session_id, "while it works").await;
    assert_eq!(harness.liveness(), Some("working"));

    let host = create_host_ingestion();
    host.ingest(&harness.events(0)).await.unwrap();
    let (before, fed) = (host.log(), harness.mark());
    rewind_past(&harness, &session, &sent).await;
    let rewound = harness.events(fed);
    assert_eq!(
        rows(&call_and_task_ends(&harness, fed), &["type", "itemId", "payload.taskId", "payload.status"]),
        ["item.completed:call_child_ls:undefined:failed", "task.completed:undefined:ses_bg:stopped"],
        "the call it finished is not closed again"
    );
    assert_eq!(harness.liveness(), None);
    host.ingest(&rewound).await.unwrap();
    assert_eq!(rosters_after_revert(&before, &host.log()), INTERRUPTED);

    let after = harness.mark();
    harness.fake.push_all(settles("ses_bg"));
    harness.drained_with(&session.session_id(), "after its late end").await;
    assert_eq!(rows_of_agent(&harness, after, "ses_bg"), NOTHING);
}

/// a child whose abort frames beat the Stop's own close ends stopped (its own abort error, or its call's cleanup), never failed
#[rt::test(paused)]
async fn child_whose_abort_frames_come_first_ends_stopped() {
    for (its_error, summary) in [(true, "Aborted"), (false, "Tool execution aborted")] {
        let harness = Harness::new();
        let session = harness.start().await;
        let session_id = session.session_id();
        let sent = send(&session, "delegate it").await;
        let launch = launched(&session_id, Launch { description: "list files", ..FOREGROUND });
        let [_, running] = &launch[..] else { panic!("a launch is two frames") };
        let mut cut = running.clone();
        harness.fake.push_all(run_begins(&session_id, &harness.fake.last_prompt()));
        harness.fake.push_all(launch);
        harness.fake.push(status("ses_fg", "busy"));
        harness.wait_for_where("task.started", |event| event["agentId"] == "ses_fg").await;

        // The server cancels the child while it answers the abort: its frame reaches the stream before the Stop closes anything.
        let state = &mut cut["properties"]["part"]["state"];
        state["status"] = "error".into();
        state["error"] = "Tool execution aborted".into();
        state["metadata"]["interrupted"] = true.into();
        let (world, id) = (harness.clone(), session_id.clone());
        harness.fake.once(format!("POST /session/{session_id}/abort"), move || async move {
            world.fake.push(if its_error { abort_error("ses_fg") } else { cut });
            world.drained_with(&id, "during the abort").await;
            answer(json!(true), 200)
        });
        session.interrupt_turn(Some(&sent)).await.unwrap();
        assert_eq!(harness.task_ends(0), [format!("ses_fg:stopped:{summary}")], "one end, stopped: the Stop's close found it ended");
        stop(&session, "test").await;
    }
}

/// a background child outlives its launching turn's failure (running in the roster and in liveness) and ends by its own idle and answer
#[rt::test(paused)]
async fn background_child_outlives_its_failed_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    turn_fails_after_launching(&harness, &session, BACKGROUND).await;

    // 1.18.32 keeps the job running: nothing but a cancel ends it.
    assert!(harness.task_ends(0).is_empty(), "the failed turn closes no background run");
    assert!(session.has_live_subagents());
    let liveness = harness.liveness_registry();
    assert_eq!(liveness.liveness("thread-1").map(|liveness| liveness.as_str()), Some("working"), "it holds a deploy's drain");
    let host = create_host_ingestion();
    host.ingest(&harness.events(0)).await.unwrap();
    let after_failure = host.fold();
    assert_eq!(after_failure.turns.last().unwrap().state.as_str(), "failed");
    assert_eq!(after_failure.head.unwrap().session.status.as_str(), "ready", "the session lives on: the failure was the turn's");
    let roster: Vec<(&str, &str)> = after_failure.roster.iter().map(|row| (row.id.as_str(), row.status.as_str())).collect();
    assert_eq!(roster, [("ses_bg", "running")], "the roster reads it working, never interrupted");

    // Its run ends, its answer wakes the parent, and the reply runs as a turn.
    let fed = harness.mark();
    let reply = first_reply(&session_id);
    let answered = injected(&session_id, FIRST, "ses_bg", "Found README.md.", Some("list files"));
    harness.fake.push_all([settles("ses_bg"), answered, reply.begins, reply.streams, reply.ends, settles(&session_id)].concat());
    assert_eq!(harness.wait_for_end(FIRST).await["payload"]["state"], "completed");
    assert_eq!(harness.task_ends(0), ["ses_bg:completed", "ses_bg:completed:Found README.md."]);
    for event in harness.events(fed) {
        liveness.observe(&event);
    }
    assert_eq!(liveness.liveness("thread-1"), None);
    host.ingest(&harness.events(fed)).await.unwrap();
    assert_eq!(roster_row(&host, "ses_bg"), Some(("completed".to_owned(), Some("Found README.md.".to_owned()))));
}

/// a foreground child of a failed turn is still closed stopped
#[rt::test(paused)]
async fn foreground_child_of_a_failed_turn_is_closed() {
    let harness = Harness::new();
    let session = harness.start().await;
    turn_fails_after_launching(&harness, &session, FOREGROUND).await;
    assert_eq!(harness.task_ends(0), ["ses_fg:stopped:Rate limit exceeded"]);
    assert!(!session.has_live_subagents());
}

/// a Stop closes every child, a background one too: the abort cancels its job
#[rt::test(paused)]
async fn stop_closes_every_child() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = send(&session, "delegate it").await;
    harness.fake.push_all([launched(&session_id, BACKGROUND), launched(&session_id, FOREGROUND)].concat());
    harness.wait_for_where("task.started", |event| event["agentId"] == "ses_fg").await;
    session.interrupt_turn(Some(&sent)).await.unwrap();
    let mut ends = harness.task_ends(0);
    ends.sort();
    assert_eq!(ends, ["ses_bg:stopped:interrupted", "ses_fg:stopped:interrupted"]);
    assert!(!session.has_live_subagents());
}

// --- A child the Stop closed that runs on (README observation 29) ---

/// A background child launched in a turn, then the user's Stop, which closes it.
async fn stopped_with_child(harness: &Harness) -> (Session, String) {
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = send(&session, "delegate it").await;
    harness.fake.push_all([run_begins(&session_id, &harness.fake.last_prompt()), launched(&session_id, BACKGROUND)].concat());
    harness.wait_for_where("task.started", |event| event["agentId"] == "ses_bg").await;
    session.interrupt_turn(Some(&sent)).await.unwrap();
    assert_eq!(harness.task_ends(0), ["ses_bg:stopped:interrupted"], "the Stop closed it, on the adapter's word");
    (session, session_id)
}

/// The launch a `task.started` names.
fn launch_of(started: &Value) -> String {
    started["payload"]["toolUseId"].as_str().filter(|id| !id.is_empty()).expect("a start names its launch").to_owned()
}

fn some(text: &str) -> Option<String> {
    Some(text.to_owned())
}

/// a child that survives the Stop is relaunched on the server's word: the roster reads it running, then completed with its own answer
#[rt::test(paused)]
async fn surviving_child_is_relaunched() {
    let harness = Harness::new();
    // The abort never reaches it (a `task_id` extension's run, a job started after the abort listed the jobs): the server still runs it after.
    harness.fake.runs(&["ses_bg"]);
    let (session, session_id) = stopped_with_child(&harness).await;
    assert_eq!(harness.liveness(), None, "closed, it held no drain");
    let host = create_host_ingestion();
    host.ingest(&harness.events(0)).await.unwrap();
    assert_eq!(roster_row(&host, "ses_bg").unwrap().0, "interrupted", "the Stop's own end");
    let head = host.fold().head.unwrap();
    assert_eq!(head.session.status.as_str(), "ready", "the Stop ended a turn, not the session: live, so the roster can read a run in it");

    let fed = harness.mark();
    let revival = harness.next_start_of("ses_bg");
    harness.fake.push_all(child_streams("ses_bg", "a.ts, README.md"));
    let launch = launch_of(&revival.await);
    assert_ne!(launch, "call_bg", "a new launch id reopens the roster's row");
    assert!(session.has_live_subagents(), "back in the adapter's live set: a Stop or the exit closes it");
    assert_eq!(harness.liveness(), Some("working"), "it holds a deploy's drain again");
    host.ingest(&harness.events(fed)).await.unwrap();
    assert_eq!(roster_row(&host, "ses_bg"), Some(("running".to_owned(), None)), "nothing of the Stop's end, its summary included, on the reopened run");

    // Its run calls a tool, ends, and its answer reaches the parent (the Stop's leftovers still linger there: no new run has said busy).
    let fed = harness.mark();
    harness.fake.push(child_call("ses_bg"));
    harness.fake.push_all(settles("ses_bg"));
    harness.fake.push_all(injected(&session_id, "msg_answer", "ses_bg", "Found README.md.", Some("list files")));
    let answered = |event: &Value| event["payload"]["taskId"] == "ses_bg" && event["payload"]["summary"] == "Found README.md.";
    harness.wait_for_where("task.completed", answered).await;
    assert_eq!(harness.task_ends(fed), ["ses_bg:completed", "ses_bg:completed:Found README.md."], "one end, one result");
    for event in harness.task_events(fed) {
        assert_eq!(event["payload"]["toolUseId"], launch, "{} names the reopened run's launch", event["type"]);
    }
    assert_eq!(harness.liveness(), None, "its own end drops it");
    host.ingest(&harness.events(fed)).await.unwrap();
    assert_eq!(roster_row(&host, "ses_bg"), Some(("completed".to_owned(), some("Found README.md."))));
    stop(&session, "test").await;
    assert!(!harness.task_ends(0).iter().any(|row| row.ends_with(":stopped:test")), "a finished run is not closed again");
}

/// a second Stop closes a relaunched child, and a confirmed report relaunches it again under its next id
#[rt::test(paused)]
async fn second_stop_closes_a_relaunched_child() {
    let harness = Harness::new();
    harness.fake.runs(&["ses_bg"]);
    let (session, _) = stopped_with_child(&harness).await;
    let first = harness.next_start_of("ses_bg");
    harness.fake.push_all(child_streams("ses_bg", "a.ts"));
    let first_launch = launch_of(&first.await);
    assert_ne!(first_launch, "call_bg");

    // The second Stop reaches nothing either: the server still runs it.
    let fed = harness.mark();
    session.interrupt_turn(None).await.unwrap();
    assert_eq!(harness.task_ends(fed), ["ses_bg:stopped:interrupted"], "the relaunched run is in the live set: the Stop closes it");
    assert_eq!(harness.liveness(), None);
    let host = create_host_ingestion();
    host.ingest(&harness.events(0)).await.unwrap();
    let ingested = harness.mark();
    assert_eq!(roster_row(&host, "ses_bg").unwrap().0, "interrupted");

    let second = harness.next_start_of("ses_bg");
    harness.fake.push(child_call("ses_bg"));
    assert_ne!(launch_of(&second.await), first_launch, "each relaunch has its own id");
    host.ingest(&harness.events(ingested)).await.unwrap();
    assert_eq!(roster_row(&host, "ses_bg").unwrap().0, "running");
    assert_eq!(harness.liveness(), Some("working"));
    stop(&session, "tab closed").await;
    let stopped: Vec<String> = harness.task_ends(0).into_iter().filter(|row| row.starts_with("ses_bg:stopped")).collect();
    let expected = ["ses_bg:stopped:interrupted", "ses_bg:stopped:interrupted", "ses_bg:stopped:tab closed"];
    assert_eq!(stopped, expected, "and the exit closes the run in progress, as any");
}

/// a NESTED subagent that survives the Stop is relaunched too: its first start names its call, and it reads running, then completed with its own answer
#[rt::test(paused)]
async fn nested_subagent_is_relaunched() {
    let harness = Harness::new();
    harness.fake.runs(&["ses_gc"]);
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = send(&session, "delegate it").await;
    // The child launches a grandchild of its own, in the background: the grandchild's `session.created`, then the CHILD's own `task` part.
    let grandchild_start = harness.next_start_of("ses_gc");
    let nested = Launch { child_id: "ses_gc", call_id: "call_gc", description: "dig deeper", background: true };
    let begins = run_begins(&session_id, &harness.fake.last_prompt());
    harness.fake.push_all([begins, launched(&session_id, BACKGROUND), launched("ses_bg", nested)].concat());
    let first = grandchild_start.await;
    assert_eq!(first["payload"]["toolUseId"], "call_gc", "its FIRST start names a launch: the child's own call");
    assert_eq!(first["payload"]["parentAgentId"], "ses_bg");
    session.interrupt_turn(Some(&sent)).await.unwrap();
    let mut ends = harness.task_ends(0);
    ends.sort();
    assert_eq!(ends, ["ses_bg:stopped:interrupted", "ses_gc:stopped:interrupted"]);

    let host = create_host_ingestion();
    let fed = harness.mark();
    host.ingest(&harness.events(0)).await.unwrap();
    let revival = harness.next_start_of("ses_gc");
    harness.fake.push_all(child_streams("ses_gc", "found it"));
    assert_ne!(launch_of(&revival.await), "call_gc", "a new activation reopens the grandchild");
    host.ingest(&harness.events(fed)).await.unwrap();
    let fed = harness.mark();
    assert_eq!(roster_row(&host, "ses_gc").unwrap().0, "running", "reopened");
    assert_eq!(harness.liveness(), Some("working"));

    // Its run ends, and its answer is prompted into the child that launched it.
    harness.fake.push_all(settles("ses_gc"));
    harness.fake.push_all(injected("ses_bg", "msg_gc_answer", "ses_gc", "Deep answer.", Some("dig deeper")));
    let answered = |event: &Value| event["payload"]["taskId"] == "ses_gc" && event["payload"]["summary"] == "Deep answer.";
    harness.wait_for_where("task.completed", answered).await;
    host.ingest(&harness.events(fed)).await.unwrap();
    assert_eq!(roster_row(&host, "ses_gc"), Some(("completed".to_owned(), some("Deep answer."))));
    assert_eq!(harness.liveness(), None);
}

/// after a failed admission a relaunched child holds the drain, but reads interrupted: that session reads error, which the roster takes for dead
#[rt::test(paused)]
async fn relaunched_child_after_a_failed_admission() {
    let harness = Harness::new();
    harness.fake.runs(&["ses_bg"]);
    let session = harness.start().await;
    // The prompt's message never shows: machine (3) fails the turn and aborts, closing the child the turn launched.
    let sent = send(&session, "delegate it").await;
    harness.fake.push_all(launched(&session.session_id(), BACKGROUND));
    harness.wait_for_end(&sent).await;
    assert_eq!(rows(&harness.of_type("task.completed"), &["payload.taskId", "payload.status"]), ["ses_bg:stopped"]);

    let revival = harness.next_start_of("ses_bg");
    harness.fake.push_all(child_streams("ses_bg", "a.ts"));
    assert_ne!(launch_of(&revival.await), "call_bg", "a new activation reopens the child");
    assert_eq!(harness.liveness(), Some("working"), "the drain waits for it");
    let host = create_host_ingestion();
    host.ingest(&harness.events(0)).await.unwrap();
    assert_eq!(host.fold().head.unwrap().session.status.as_str(), "error", "a failed admission keeps its transport doubt");
    let status = roster_row(&host, "ses_bg").unwrap().0;
    assert_eq!(status, "interrupted", "the documented exception: the roster reads no run of a session it takes for dead");
}

/// a child the Stop ended sends its leftovers: the server says it runs nothing, and it stays ended
#[rt::test(paused)]
async fn ended_child_stays_ended() {
    let harness = Harness::new();
    let (_session, session_id) = stopped_with_child(&harness).await;
    let fed = harness.mark();
    let status_reads = || harness.fake.count("GET", "/session/status");
    let reads_before = status_reads();
    // Its run's last frames, published before its cancel, reach the stream late.
    let asked = harness.next_request("GET", "/session/status");
    harness.fake.push(status("ses_bg", "busy"));
    harness.fake.push_all(child_streams("ses_bg", "a.ts"));
    asked.await;
    next_turn().await;
    assert_eq!(status_reads() - reads_before, 1, "one question for the whole burst");
    assert!(harness.of_type_from(fed, "task.started").is_empty(), "the idle child stays ended");
    // Told it runs nothing, more of its text asks nothing more; a `busy` asks again.
    harness.fake.push(child_delta("ses_bg", ", b.ts"));
    harness.drained_with(&session_id, "after another leftover").await;
    assert_eq!(status_reads() - reads_before, 1);
    let asked_again = harness.next_request("GET", "/session/status");
    harness.fake.push(status("ses_bg", "busy"));
    asked_again.await;
    next_turn().await;
    assert_eq!(status_reads() - reads_before, 2);
    harness.fake.push(abort_error("ses_bg"));
    harness.fake.push_all(idles("ses_bg"));
    harness.drained_with(&session_id, "after the leftovers").await;
    assert_eq!(harness.task_events(fed), NOTHING, "no start, no end: it stays ended on the Stop's word");
    assert_eq!(harness.liveness(), None);
}

/// a child the Stop closed that reports while the server cannot say counts live again: the drain outranks a duplicate row
#[rt::test(paused)]
async fn child_the_server_cannot_judge_counts_live() {
    let harness = Harness::new();
    stopped_with_child(&harness).await;
    harness.fake.boom_once("GET /session/status");
    let revival = harness.next_start_of("ses_bg");
    harness.fake.push_all(child_streams("ses_bg", "a.ts"));
    revival.await;
    assert_eq!(harness.liveness(), Some("working"));
}

/// a report from a child the Stop closed, arriving while a later Stop is under way, is judged after that Stop: its abort may end the child
#[rt::test(paused)]
async fn report_during_a_later_stop_is_judged_after_it() {
    let harness = Harness::new();
    let (session, session_id) = stopped_with_child(&harness).await;
    // Until the second Stop's abort, the child runs; that abort cancels it.
    harness.fake.runs(&["ses_bg"]);
    let abort = harness.fake.hold(format!("POST /session/{session_id}/abort"), |fake| {
        fake.runs(&[]);
        answer(json!(true), 200)
    });
    let stopping = session.interrupt_turn(None);
    abort.sent().await;
    let (reads_before, fed) = (harness.fake.count("GET", "/session/status"), harness.mark());
    harness.fake.push_all(child_streams("ses_bg", "a.ts"));
    harness.drained_with(&session_id, "during the second Stop").await;
    next_turn().await;
    let reads = harness.fake.count("GET", "/session/status");
    assert_eq!(reads, reads_before, "no question to the server while the abort that may end the child is under way");
    let asked = harness.next_request("GET", "/session/status");
    abort.answer();
    stopping.await.unwrap();
    asked.await;
    next_turn().await;
    assert!(harness.of_type_from(fed, "task.started").is_empty(), "the abort ended it: no revival");
}

/// a Stop that begins and ends while the server is asked about a child makes that answer stale: it asks again, and does not relaunch a child it ended
#[rt::test(paused)]
async fn stop_during_the_question_makes_its_answer_stale() {
    let harness = Harness::new();
    // The server runs the child until the Stop below, whose abort ends it.
    let (session, _) = stopped_with_child(&harness).await;
    let question = harness.fake.hold("GET /session/status", |_| answer(json!({ "ses_bg": { "type": "busy" } }), 200));
    let fed = harness.mark();
    harness.fake.push_all(child_streams("ses_bg", "a.ts"));
    question.sent().await;
    session.interrupt_turn(None).await.unwrap();
    let reads = harness.fake.count("GET", "/session/status");
    question.answer();
    let moved = || harness.fake.count("GET", "/session/status") > reads || !harness.of_type_from(fed, "task.started").is_empty();
    harness.until("a second question", || moved().then_some(())).await;
    next_turn().await;
    assert!(harness.of_type_from(fed, "task.started").is_empty(), "the second answer is the one that counts: the Stop ended it");
    assert_eq!(harness.liveness(), None);
}

/// a child whose own idle arrives while the server is asked about it is not revived: that report was its last
#[rt::test(paused)]
async fn child_idle_during_the_question_is_not_revived() {
    let harness = Harness::new();
    let (_session, session_id) = stopped_with_child(&harness).await;
    harness.fake.runs(&["ses_bg"]);
    let question = harness.fake.hold("GET /session/status", |_| answer(json!({ "ses_bg": { "type": "busy" } }), 200));
    let fed = harness.mark();
    harness.fake.push_all(child_streams("ses_bg", "a.ts"));
    question.sent().await;
    harness.fake.push_all(idles("ses_bg"));
    harness.drained_with(&session_id, "after its idle").await;
    question.answer();
    next_turn().await;
    assert_eq!(harness.task_events(fed), NOTHING);
    assert_eq!(harness.liveness(), None);
}

/// the session stopping during the woken reply settles its turn before session.exited
#[rt::test(paused)]
async fn stop_settles_the_woken_turn_before_the_exit() {
    let harness = Harness::new();
    let (session, _) = woken_mid_reply(&harness).await;
    stop(&session, "tab closed").await;
    assert_eq!(harness.turn_ends(0)[0], "msg_injected:interrupted");
    assert!(harness.last_of("turn.completed") < harness.last_of("session.exited"));
}

fn summary_of(session_id: &str, text: &str) -> Reply {
    compaction_summary(WokenReplyInput { session_id, prompt_id: "msg_compaction", reply_id: "msg_summary", text }).into()
}

/// the host's own /compact runs no turn: its summary streams while summarize runs, and opens nothing
#[rt::test(paused)]
async fn host_compaction_runs_no_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    // `summarize` answers only once its run has ended (fixture 09): hold it open while the compaction's frames arrive, as the server does.
    let summarize = harness.fake.hold(format!("POST /session/{session_id}/summarize"), |_| answer(json!(true), 200));
    let compacting = session.compact();
    summarize.sent().await;
    let summary = summary_of(&session_id, "## Objective");
    let prompt = raw(compaction_prompt(CompactionPromptInput { session_id: &session_id, prompt_id: "msg_compaction", auto: false }));
    harness.fake.push_all([prompt, summary.begins, summary.streams, summary.ends].concat());
    harness.fake.push(frame("session.compacted", &session_id, json!({})));
    harness.drained_with(&session_id, "during the compaction").await;
    summarize.answer();
    compacting.await.unwrap();
    harness.fake.push_all(settles(&session_id));
    harness.drained_with(&session_id, "after the compaction").await;
    assert!(harness.of_type("turn.started").is_empty());
    assert_eq!(reads(&session).1, None);
}

/// a woken run that compacts first runs as one turn from its summary on, which the run's idle settles
#[rt::test(paused)]
async fn woken_run_that_compacts_first_is_one_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let summary = summary_of(&session_id, "## Goal");
    let reply = reply(&session_id, "msg_continue", "msg_reply", "Done.");
    // The answer, then a run that compacts before it replies (1.18.32's `SessionPrompt.run`: the context was already full).
    let prompt = raw(compaction_prompt(CompactionPromptInput { session_id: &session_id, prompt_id: "msg_compaction", auto: true }));
    harness.fake.push_all([first_answer(&session_id), vec![status(&session_id, "busy")], prompt, summary.begins, summary.streams].concat());
    harness.wait_for("content.delta").await;
    assert_eq!(harness.turns_of("turn.started"), ["msg_compaction"], "the thread reads working through the compaction");
    assert_eq!(reads(&session), running("msg_compaction"));

    let continues = raw(compaction_continues(&session_id, "msg_continue"));
    harness.fake.push_all([summary.ends, continues, reply.begins, reply.streams, reply.ends, settles(&session_id)].concat());
    let completed = harness.wait_for("turn.completed").await;
    assert_eq!(completed["turnId"], "msg_compaction");
    assert_eq!(completed["payload"]["state"], "completed");
    let input_tokens = &completed["payload"]["tokenUsage"]["inputTokens"];
    assert_eq!(input_tokens, 1_346 + 42_514, "the reply's step alone: the summary call stays off the turn's usage");
    assert_eq!(harness.of_type("turn.started").len(), 1);
}

/// a rewind's fork is the past: its copied messages, delivered late, open no turn
#[rt::test(paused)]
async fn copied_messages_open_no_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    // The first exchange's reply never completed: its run died with a server (`time.completed` unset). A fork copies it whole, under new ids.
    harness.fake.faithful_forks.set(true);
    harness.fake.says(&[("msg_p0", "user"), ("msg_a0", "assistant"), ("msg_p1", "user"), ("msg_a1", "assistant")]);
    session.rollback_thread(cut("msg_p1", &["msg_a0"])).await.unwrap();
    let fork_id = session.session_id();
    // The copy's frames, reaching the stream only after the thread moved onto the fork.
    let (prompt, reply) = (format!("{fork_id}-msg-1"), format!("{fork_id}-msg-2"));
    let info = json!({ "id": reply, "role": "assistant", "parentID": prompt, "sessionID": fork_id, "time": { "created": 1 } });
    harness.fake.push_all([status(&fork_id, "busy"), user_message(&fork_id, &prompt), frame("message.updated", &fork_id, json!({ "info": info }))]);
    harness.drained_with(&fork_id, "after the rewind").await;
    assert!(harness.of_type("turn.started").is_empty());
    assert_eq!(reads(&session).1, None);
}

// --- After a Stop: the stopped run's leftovers, then a new run's own turn ---

/// A turn whose run is streaming (its prompt, `busy`, the reply and a text part); its id.
async fn turn_streaming(harness: &Harness, session: &Session) -> String {
    let session_id = session.session_id();
    let sent = send(session, "run it").await;
    let prompt_id = harness.fake.last_prompt();
    harness.fake.push_all(run_begins(&session_id, &prompt_id));
    let info = json!({ "id": "msg_stopped_reply", "role": "assistant", "parentID": prompt_id, "sessionID": session_id });
    let part =
        json!({ "id": "prt_stopped_text", "messageID": "msg_stopped_reply", "sessionID": session_id, "type": "text", "text": "", "time": { "start": 1 } });
    harness.fake.push(frame("message.updated", &session_id, json!({ "info": info })));
    harness.fake.push(frame("message.part.updated", &session_id, json!({ "part": part })));
    harness.fake.push(stopped_delta(&session_id, "Working"));
    harness.wait_for_where("content.delta", |event| event["itemId"] == "prt_stopped_text").await;
    sent
}

fn stopped_delta(session_id: &str, delta: &str) -> Value {
    let properties = json!({ "messageID": "msg_stopped_reply", "partID": "prt_stopped_text", "field": "text", "delta": delta });
    frame("message.part.delta", session_id, properties)
}

/// What the stopped run still sends once the abort has answered, in 1.18.32's order (read from the source): a `busy` it wrote before the interrupt and a
/// delta; `SessionProcessor.halt`'s abort error and idle; the cleanup (the text part closed, the reply completed with its error); then the runner's own
/// idle, published once the run's fiber has ended.
fn stopped_run_leftovers(session_id: &str) -> Vec<Value> {
    let part = json!({
        "id": "prt_stopped_text", "messageID": "msg_stopped_reply", "sessionID": session_id, "type": "text", "text": "Working on it",
        "time": { "start": 1, "end": 2 }
    });
    let info = json!({
        "id": "msg_stopped_reply",
        "role": "assistant",
        "sessionID": session_id,
        "error": { "name": "MessageAbortedError", "data": { "message": "Aborted" } },
        "time": { "created": 1, "completed": 3 }
    });
    let begins = vec![status(session_id, "busy"), stopped_delta(session_id, " on it"), abort_error(session_id)];
    let cleanup =
        vec![frame("message.part.updated", session_id, json!({ "part": part })), frame("message.updated", session_id, json!({ "info": info }))];
    [begins, idles(session_id), cleanup, idles(session_id)].concat()
}

/// Every event after `from` that writes a row of the thread's own timeline.
fn timeline_rows(harness: &Harness, from: usize) -> Vec<Value> {
    let written = |event: &Value| ["content.", "item.", "turn."].iter().any(|prefix| event["type"].as_str().unwrap().starts_with(prefix));
    harness.values(from).into_iter().filter(written).collect()
}

const NOTHING: [Value; 0] = [];

/// after a Stop, a background answer's run is a new run: its reply is written on its own woken turn, the stopped run's late frames still dropped
#[rt::test(paused)]
async fn new_run_after_a_stop_gets_its_own_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let stopped = turn_streaming(&harness, &session).await;
    session.interrupt_turn(Some(&stopped)).await.unwrap();
    let fed = harness.mark();

    harness.fake.push_all(stopped_run_leftovers(&session_id));
    harness.drained_with(&session_id, "after the stopped run").await;
    assert_eq!(timeline_rows(&harness, fed), NOTHING, "the stopped run's late frames write nothing");

    // A background job's answer, injected once the abort had found the runner idle, starts the parent again: that run's `busy`, then its reply.
    harness.fake.push_all(first_run(&session_id));
    assert_eq!(harness.wait_for_end(FIRST).await["payload"]["state"], "completed");
    assert_eq!(harness.turns_of("turn.started"), [stopped.as_str(), FIRST], "the new run opened its own turn");
    assert_eq!(
        rows(&harness.of_type_from(fed, "content.delta"), &["turnId", "payload.delta"]),
        [format!("{FIRST}:{FIRST_TEXT}")],
        "the woken reply is written, on its turn, and nothing of the stopped run"
    );
}

/// after a Stop, a new run whose busy arrives before the abort answers still gets its woken turn once the abort is over
#[rt::test(paused)]
async fn new_run_begun_before_the_abort_answers_gets_its_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let stopped = turn_streaming(&harness, &session).await;
    let abort = harness.fake.hold(format!("POST /session/{session_id}/abort"), |_| answer(json!(true), 200));
    let stopping = session.interrupt_turn(Some(&stopped));
    abort.sent().await;
    // The stream wins the race: the stopped run's teardown, the answer's prompt and the new run's `busy`, all before the abort's own answer.
    let reply = first_reply(&session_id);
    let (busy, begins): (Vec<Value>, Vec<Value>) = reply.begins.into_iter().partition(|frame| frame["type"] == "session.status");
    harness.fake.push_all(stopped_run_leftovers(&session_id).into_iter().skip(2));
    harness.fake.push_all([first_answer(&session_id), busy].concat());
    harness.drained_with(&session_id, "during the abort").await;
    abort.answer();
    stopping.await.unwrap();

    harness.fake.push_all([begins, reply.streams, reply.ends, settles(&session_id)].concat());
    assert_eq!(harness.wait_for_end(FIRST).await["payload"]["state"], "completed");
    assert_eq!(harness.first("turn.aborted")["turnId"], stopped);
    assert!(harness.turns_of("content.delta").iter().any(|turn| turn == FIRST), "the woken reply is written on its own turn");
}

/// while a Stop is under way, a run the abort then cancels says busy after an idle: its reply opens no turn, before the abort answers or after
#[rt::test(paused)]
async fn run_the_abort_cancels_opens_no_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let abort = harness.fake.hold(format!("POST /session/{session_id}/abort"), |_| answer(json!(true), 200));
    // A Stop with no turn running: the session-scoped one that stops background work.
    let stopping = session.interrupt_turn(None);
    abort.sent().await;
    let fed = harness.mark();
    // An idle, then a run an injected answer started, which the abort, still under way, cancels: its reply begins, then its own teardown's idle.
    let reply = first_reply(&session_id);
    let teardown = [vec![abort_error(&session_id)], idles(&session_id)].concat();
    harness.fake.push_all([idles(&session_id), first_answer(&session_id), reply.begins, reply.streams, teardown].concat());
    harness.drained_with(&session_id, "during the abort").await;
    assert_eq!(timeline_rows(&harness, fed), NOTHING, "no turn for a run the abort under way may end");
    abort.answer();
    stopping.await.unwrap();
    harness.fake.push_all(reply.ends);
    harness.drained_with(&session_id, "after the abort").await;
    assert_eq!(timeline_rows(&harness, fed), NOTHING, "its idle came after its busy: nothing to end");
}

/// when the stream wins the race and the boundary is crossed early, the cancelled run's own abort error is an echo: no failure, no error
#[rt::test(paused)]
async fn cancelled_runs_abort_error_is_an_echo() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let abort = harness.fake.hold(format!("POST /session/{session_id}/abort"), |_| answer(json!(true), 200));
    let stopping = session.interrupt_turn(None);
    abort.sent().await;
    // An idle (the last run's, ending just before the Stop), then a run an injected answer started, whose `busy` reaches us before the abort's answer.
    harness.fake.push_all([idles(&session_id), first_answer(&session_id), vec![status(&session_id, "busy")]].concat());
    harness.drained_with(&session_id, "during the abort").await;
    abort.answer();
    stopping.await.unwrap();
    let fed = harness.mark();

    // The abort cancelled that run after all: its own error.
    harness.fake.push(abort_error(&session_id));
    harness.drained_with(&session_id, "after the echo").await;
    assert_eq!(harness.of_type_from(fed, "runtime.error"), NOTHING, "the echo of an abort is no provider error");
    assert!(!harness.turn_ends(fed).iter().any(|end| end.ends_with(":failed")));
    assert_ne!(reads(&session).0, "error");

    // One echo only: a second abort error, before any idle, is the provider's word again.
    harness.fake.push(abort_error(&session_id));
    assert_eq!(harness.wait_for("runtime.error").await["payload"]["message"], "Aborted");
}

/// the echo is expected only until the parent's next idle, in either spelling: after a real new run, an abort error nobody here sent is reported
#[rt::test(paused)]
async fn echo_is_expected_until_the_next_idle() {
    // 1.18.32 ends a run with `session.status {idle}` and `session.idle`; 1.18.5 after an abort with `session.idle` alone (fixtures README observation 6).
    for by_status in [true, false] {
        let harness = Harness::new();
        let session = harness.start().await;
        let session_id = session.session_id();
        let stopped = turn_streaming(&harness, &session).await;
        session.interrupt_turn(Some(&stopped)).await.unwrap();
        // The stopped run's teardown, then a real new run, which ends, with no echo.
        harness.fake.push_all(stopped_run_leftovers(&session_id));
        harness.fake.push(status(&session_id, "busy"));
        harness.fake.push(if by_status { status(&session_id, "idle") } else { session_idle(&session_id) });
        harness.drained_with(&session_id, "after the new run").await;
        let fed = harness.mark();
        harness.fake.push(abort_error(&session_id));
        let reported = harness.until("runtime.error", || harness.of_type_from(fed, "runtime.error").into_iter().next()).await;
        assert_eq!(reported["payload"]["message"], "Aborted", "by session.status: {by_status}");
        stop(&session, "test").await;
    }
}

/// a host turn sent after a Stop is no abort's victim: an abort error mid-turn fails it, whichever of its busy and its prompt's answer comes first
#[rt::test(paused)]
async fn turn_after_a_stop_fails_by_its_own_abort() {
    // Its busy before the prompt's answer: the busy ends the interruption (`awaiting_busy_after_interruption`). The answer first (fixture 10's order: the
    // busy comes 30 ms after it), and the interruption's residue outlives the busy until the turn settles. Neither may take the turn's own abort for the
    // Stop's echo.
    for order in ["busy first", "answer first"] {
        let harness = Harness::new();
        let session = harness.start().await;
        let session_id = session.session_id();
        let stopped = turn_streaming(&harness, &session).await;
        session.interrupt_turn(Some(&stopped)).await.unwrap();
        harness.fake.push_all(stopped_run_leftovers(&session_id));
        harness.drained_with(&session_id, "after the leftovers").await;

        // The user's next message. `send_turn` prompts only once every interrupt is over, so its run starts after the abort did, whose echo came first.
        if order == "busy first" {
            let (world, id) = (harness.clone(), session_id.clone());
            harness.fake.once(format!("POST /session/{session_id}/prompt_async"), move || async move {
                world.fake.push_all(run_begins(&id, &world.fake.last_prompt()));
                world.drained_with(&id, "before the prompt's answer").await;
                no_content()
            });
        }
        let next = send(&session, "go on").await;
        if order == "answer first" {
            harness.fake.push_all(run_begins(&session_id, &harness.fake.last_prompt()));
        }
        harness.drained_with(&session_id, "after its busy").await;
        let fed = harness.mark();

        // An abort nobody here sent (another client's, say) ends the turn it ran in.
        harness.fake.push(abort_error(&session_id));
        harness.drained_with(&session_id, "after the abort error").await;
        assert_eq!(harness.turn_ends(fed), [format!("{next}:failed")], "{order}: the turn's own abort is the provider's word");
        assert_eq!(rows(&harness.of_type_from(fed, "runtime.error"), &["payload.message"]), ["Aborted"], "{order}");
        stop(&session, "test").await;
    }
}

/// an abort error that may still be the Stop's echo fails no host turn: before the stopped run's idle came, or before the turn's prompt was taken
#[rt::test(paused)]
async fn possible_echo_fails_no_host_turn() {
    let nothing_failed = |harness: &Harness, fed: usize, title: &str| {
        assert_eq!(harness.of_type_from(fed, "runtime.error"), NOTHING, "{title}");
        assert!(!harness.turn_ends(fed).iter().any(|end| end.ends_with(":failed")), "{title}");
    };

    // The turn's prompt taken and its run under way, but nothing of the stopped run seen since the Stop: its abort error may still be on its way.
    {
        let harness = Harness::new();
        let session = harness.start().await;
        let session_id = session.session_id();
        let stopped = turn_streaming(&harness, &session).await;
        session.interrupt_turn(Some(&stopped)).await.unwrap();
        send(&session, "go on").await;
        harness.fake.push_all(run_begins(&session_id, &harness.fake.last_prompt()));
        harness.drained_with(&session_id, "after its busy").await;
        let fed = harness.mark();
        harness.fake.push(abort_error(&session_id));
        harness.drained_with(&session_id, "after the late echo").await;
        nothing_failed(&harness, fed, "no idle of the stopped run yet");
        stop(&session, "test").await;
    }

    // The stopped run's idle come, but the turn's prompt not taken yet: its run cannot have begun, so an abort error now is not its own.
    {
        let harness = Harness::new();
        let session = harness.start().await;
        let session_id = session.session_id();
        let stopped = turn_streaming(&harness, &session).await;
        session.interrupt_turn(Some(&stopped)).await.unwrap();
        harness.fake.push_all(stopped_run_leftovers(&session_id));
        harness.drained_with(&session_id, "after the leftovers").await;
        let prompt = harness.fake.hold(format!("POST /session/{session_id}/prompt_async"), |_| no_content());
        let sending = session.send_turn(turn("go on"));
        prompt.sent().await;
        let fed = harness.mark();
        harness.fake.push(abort_error(&session_id));
        harness.drained_with(&session_id, "after an abort error before the prompt was taken").await;
        nothing_failed(&harness, fed, "the prompt not taken yet");
        prompt.answer();
        sending.await.unwrap();
        stop(&session, "test").await;
    }
}

/// after a Stop whose abort request failed, an abort error before the run's idle is still the Stop's echo: it fails nothing, and the idle then ends the
/// turn as the Stop would have
#[rt::test(paused)]
async fn echo_after_a_failed_stop_fails_nothing() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let stopped = turn_streaming(&harness, &session).await;
    // The abort's answer is an error, and nothing on the stream has said yet that the run stopped: the turn stays the thread's.
    harness.fake.boom_once(format!("POST /session/{session_id}/abort"));
    assert!(session.interrupt_turn(Some(&stopped)).await.is_err());
    let fed = harness.mark();
    harness.fake.push(abort_error(&session_id));
    harness.drained_with(&session_id, "after the abort error").await;
    assert_eq!(harness.of_type_from(fed, "runtime.error"), NOTHING);
    assert_eq!(harness.of_type_from(fed, "turn.completed"), NOTHING, "the Stop's own turn is not failed by the Stop's echo");
    harness.fake.push_all(idles(&session_id));
    harness.wait_for_where("turn.aborted", |event| event["turnId"] == stopped).await;
}

/// a Stop whose abort request failed: the stream's or the server's word that the run ended settles the turn as the abort would have (two idle frames or
/// a lone one, before the failure or after it, or a reconnect's status poll); without that word, the next Stop asks the server again; and the next run is
/// a new one
#[rt::test(paused)]
async fn failed_stop_ends_with_the_run() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Order {
        BeforeTheFailure,
        AfterTheFailure,
        AfterTheFailureALoneIdle,
        AfterAReconnect,
        NoWord,
    }
    use Order::*;
    for order in [BeforeTheFailure, AfterTheFailure, AfterTheFailureALoneIdle, AfterAReconnect, NoWord] {
        // What follows the stopped run: a background answer that wakes the parent into a run of its own, or the user's next turn, aborted by someone else.
        for after in ["a woken run", "the next turn's own abort"] {
            let title = format!("{order:?} / {after}");
            let harness = Harness::new();
            let session = harness.start().await;
            let session_id = session.session_id();
            let stopped = turn_streaming(&harness, &session).await;
            let abort_path = format!("/session/{session_id}/abort");
            let aborts = || harness.fake.count("POST", &abort_path);
            // The server stops the run and says so (its abort error, then its idle: 1.18.32 both idle frames, 1.18.5's abort a lone session.idle), but the
            // abort's own answer is an error.
            let run_ends = [vec![abort_error(&session_id)], idles(&session_id)].concat();
            let (world, id, ends) = (harness.clone(), session_id.clone(), run_ends.clone());
            harness.fake.once(format!("POST {abort_path}"), move || async move {
                if order == BeforeTheFailure {
                    world.fake.push_all(ends);
                    world.drained_with(&id, "during the abort").await;
                }
                boom()
            });
            let first = session.interrupt_turn(Some(&stopped)).await;
            if order == BeforeTheFailure {
                first.unwrap();
            } else {
                assert!(first.is_err(), "{title}");
                assert!(harness.of_type("turn.aborted").is_empty(), "{title}: the failed Stop ended nothing yet");
            }
            match order {
                BeforeTheFailure => {}
                AfterTheFailure => {
                    harness.fake.push_all(run_ends);
                    harness.wait_for("turn.aborted").await;
                }
                AfterTheFailureALoneIdle => {
                    harness.fake.push_all([abort_error(&session_id), session_idle(&session_id)]);
                    harness.wait_for("turn.aborted").await;
                }
                AfterAReconnect => {
                    // The frames that said so were lost in a gap; the reconnect asks the server (`GET /session/status`), which says the session is idle.
                    let reconnected = harness.next_stream();
                    harness.fake.end_stream();
                    reconnected.await;
                    harness.wait_for("turn.aborted").await;
                }
                NoWord => {
                    let sent = aborts();
                    // The user presses Stop again, and this abort takes: the run's end follows.
                    session.interrupt_turn(Some(&stopped)).await.unwrap();
                    assert_eq!(aborts() - sent, 1, "{title}: the retry asks the server again");
                    harness.fake.push_all(run_ends);
                }
            }
            harness.drained_with(&session_id, "after the Stop").await;
            assert_eq!(harness.turns_of("turn.aborted"), [stopped.as_str()], "{title}: the turn ends as a Stop ends it");
            assert!(!harness.turns_of("turn.completed").contains(&stopped), "{title}: once");
            assert_eq!(reads(&session).0, "ready", "{title}: the session reads ready");
            // A Stop of a turn that ended is nothing.
            let sent = aborts();
            session.interrupt_turn(Some(&stopped)).await.unwrap();
            assert_eq!(aborts(), sent, "{title}");

            // The stopped run's end was the idle after its interrupt: what runs next is a new run.
            let fed = harness.mark();
            if after == "a woken run" {
                harness.fake.push_all(first_run(&session_id));
                harness.drained_with(&session_id, "after the woken run").await;
                assert_eq!(harness.turn_ends(fed), ["msg_injected:completed"], "{title}: the woken run gets its own turn");
            } else {
                let next = send(&session, "go on").await;
                harness.fake.push_all(run_begins(&session_id, &harness.fake.last_prompt()));
                harness.drained_with(&session_id, "after its busy").await;
                harness.fake.push(abort_error(&session_id));
                harness.drained_with(&session_id, "after the abort error").await;
                let expected = [format!("{next}:failed")];
                assert_eq!(harness.turn_ends(fed), expected, "{title}: the next turn's own abort is the provider's word, never the Stop's echo");
            }
            stop(&session, "test").await;
        }
    }
}

/// a steer after a failed Stop takes the turn back: the run's own end completes it, and the background work it started runs on
#[rt::test(paused)]
async fn steer_after_a_failed_stop_takes_the_turn_back() {
    // Two late completions.
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let stopped = turn_streaming(&harness, &session).await;
    harness.fake.boom_once(format!("POST /session/{session_id}/abort"));
    assert!(session.interrupt_turn(Some(&stopped)).await.is_err());

    // The user sends a message while the turn still runs: a steer, which the run takes.
    assert_eq!(send(&session, "keep going").await, stopped, "a steer joins the running turn");
    harness.fake.has_child("ses_after");
    let requests_before = harness.fake.requests.borrow().len();
    let launch = Launch { child_id: "ses_after", call_id: "call_after", description: "dig deeper", background: true };
    harness.fake.push_all([run_begins(&session_id, &harness.fake.last_prompt()), launched(&session_id, launch), idles(&session_id)].concat());
    let ended = || harness.values(0).into_iter().find(|event| ["turn.completed", "turn.aborted"].iter().any(|kind| event["type"] == *kind));
    let ended = harness.until("the turn's end", ended).await;
    assert_eq!(ended["turnId"], stopped);
    assert_eq!(ended["type"], "turn.completed", "a steer takes the turn back from the failed Stop");
    assert_eq!(ended["payload"]["state"], "completed", "the run's own end, not the failed Stop's");
    assert!(harness.of_type("turn.aborted").is_empty());
    assert!(harness.task_ends(0).is_empty(), "the background child it started runs on");
    assert!(harness.fake.paths_after(requests_before, "POST", "/abort").is_empty(), "and nothing is aborted");
    assert_eq!(harness.liveness(), Some("working"));

    // A later Stop is a fresh one: it stops the background work.
    session.interrupt_turn(None).await.unwrap();
    assert_eq!(harness.task_ends(0), ["ses_after:stopped:interrupted"]);
}

/// A turn that launched a background child (`ses_bg`, which the server lists and runs), then a Stop whose abort request failed: the turn runs on, and the
/// child with it. The session, its id and the turn's.
async fn failed_stop_with_child(harness: &Harness) -> (Session, String, String) {
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = send(&session, "delegate it").await;
    harness.fake.push_all([run_begins(&session_id, &harness.fake.last_prompt()), launched(&session_id, BACKGROUND)].concat());
    harness.wait_for_where("task.started", |event| event["agentId"] == "ses_bg").await;
    harness.fake.has_child("ses_bg");
    harness.fake.runs(&["ses_bg"]);
    harness.fake.boom_once(format!("POST /session/{session_id}/abort"));
    assert!(session.interrupt_turn(Some(&sent)).await.is_err());
    assert!(harness.task_ends(0).is_empty(), "the failed Stop closed nothing");
    (session, session_id, sent)
}

/// Hold the abort a failed Stop's end sends `ses_bg` until it is answered: the child runs until then, and nothing after.
fn hold_child_abort(harness: &Harness) -> Held {
    harness.fake.hold("POST /session/ses_bg/abort", |fake| {
        fake.runs(&[]);
        fake.permissions_open.borrow_mut().clear();
        answer(json!(true), 200)
    })
}

/// the end of a Stop whose abort request failed closes the children, then aborts them: a child's report in between asks the server only once that abort is
/// over, so a child it ends is never relaunched — the run's idle or a reconnect's status poll
#[rt::test(paused)]
async fn failed_stops_end_aborts_the_children() {
    for reconnects in [false, true] {
        let harness = Harness::new();
        let (session, session_id, turn_id) = failed_stop_with_child(&harness).await;
        let child_abort = hold_child_abort(&harness);
        if reconnects {
            // The frames that said so were lost in a gap; the reconnect asks the server, which runs the child and not the parent.
            let reconnected = harness.next_stream();
            harness.fake.end_stream();
            reconnected.await;
        } else {
            harness.fake.push_all(idles(&session_id));
        }
        harness.wait_for_where("turn.aborted", |event| event["turnId"] == turn_id).await;
        child_abort.sent().await;
        assert_eq!(harness.task_ends(0), ["ses_bg:stopped:interrupted"], "{reconnects}: closed on the Stop's word, before its abort");
        let (reads_before, fed) = (harness.fake.count("GET", "/session/status"), harness.mark());
        // A frame of the child's run, published before that abort reached it.
        harness.fake.push_all(child_streams("ses_bg", "a.ts"));
        harness.drained_with(&session_id, "during the child's abort").await;
        next_turn().await;
        let reads = harness.fake.count("GET", "/session/status");
        assert_eq!(reads, reads_before, "{reconnects}: no question to the server while the abort that ends the child is under way");
        let asked = harness.next_request("GET", "/session/status");
        child_abort.answer();
        asked.await;
        next_turn().await;
        assert_eq!(harness.task_events(fed), NOTHING, "{reconnects}: the abort ended it: no relaunch, and no second end");
        assert_eq!(harness.liveness(), None, "{reconnects}");
        stop(&session, "test").await;
    }
}

/// the end of a Stop whose abort request failed: a request from a child that end is aborting is judged after that abort — an ask it ends gets no card
#[rt::test(paused)]
async fn request_during_the_childs_abort_is_judged_after_it() {
    let harness = Harness::new();
    let (_session, session_id, turn_id) = failed_stop_with_child(&harness).await;
    // The server lists the child's ask until the abort ends its run (1.18.32).
    harness.fake.permissions_open.replace(vec![permission_ask("per_bg", "ses_bg")]);
    let child_abort = hold_child_abort(&harness);
    harness.fake.push_all(idles(&session_id));
    harness.wait_for_where("turn.aborted", |event| event["turnId"] == turn_id).await;
    child_abort.sent().await;
    harness.fake.push(asks(permission_ask("per_bg", "ses_bg")));
    harness.drained_with(&session_id, "during the child's abort").await;
    next_turn().await;
    let asked = harness.fake.find("GET", "/permission");
    assert_eq!(asked, None, "no question to the server while the abort that may end its asker is under way");
    assert_eq!(harness.of_type("request.opened"), NOTHING, "nor a card");

    child_abort.answer();
    let rejected = harness.wait_for_request("POST", "/permission/per_bg/reply").await;
    assert_eq!(rejected.body, Some(json!({ "reply": "reject" })), "its asker is gone: released on the wire");
    assert_eq!(harness.of_type("request.opened"), NOTHING, "and no card");
}

/// a child's report the server is being asked about when a failed Stop's run ends is asked about again once that end's abort is over: the answer from
/// before it is stale
#[rt::test(paused)]
async fn answer_from_before_the_childs_abort_is_stale() {
    let harness = Harness::new();
    // A child a Stop that took ended earlier: a report of it asks the server.
    let (session, session_id) = stopped_with_child(&harness).await;
    harness.fake.push(abort_error(&session_id));
    harness.fake.push_all(idles(&session_id));
    let next = send(&session, "go on").await;
    harness.fake.push_all(run_begins(&session_id, &harness.fake.last_prompt()));
    harness.drained_with(&session_id, "the next turn runs").await;
    // That turn's Stop fails.
    harness.fake.boom_once(format!("POST /session/{session_id}/abort"));
    assert!(session.interrupt_turn(Some(&next)).await.is_err());

    // The child reports; the server is asked, and answers late: busy, as it was before the abort below, which the child runs until.
    harness.fake.runs(&["ses_bg"]);
    let question = harness.fake.hold("GET /session/status", |_| answer(json!({ "ses_bg": { "type": "busy" } }), 200));
    let fed = harness.mark();
    harness.fake.push_all(child_streams("ses_bg", "a.ts"));
    question.sent().await;
    // Meanwhile the run ends on its own, and the Stop's end aborts the child.
    harness.fake.has_child("ses_bg");
    let child_abort = hold_child_abort(&harness);
    harness.fake.push_all(idles(&session_id));
    harness.wait_for_where("turn.aborted", |event| event["turnId"] == next).await;
    child_abort.sent().await;
    question.answer();
    harness.drained_with(&session_id, "after the stale answer").await;
    next_turn().await;
    let relaunched = harness.of_type_from(fed, "task.started");
    assert_eq!(relaunched, NOTHING, "the answer from before the end's abort is stale: nothing is relaunched on it");
    let asked_again = harness.next_request("GET", "/session/status");
    child_abort.answer();
    asked_again.await;
    next_turn().await;
    assert_eq!(harness.task_events(fed), NOTHING, "asked again once that abort is over: it ended the child");
    assert_eq!(harness.liveness(), None);
}

/// after a Stop, a busy from before the stopped run's idle ends nothing: a reply to an unclaimed prompt after it still opens no turn
#[rt::test(paused)]
async fn late_busy_ends_nothing() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let stopped = turn_streaming(&harness, &session).await;
    session.interrupt_turn(Some(&stopped)).await.unwrap();
    let fed = harness.mark();

    // The stopped run's late `busy` (published before the interrupt), then a reply the server wrote to a prompt nobody claimed: no idle between.
    let reply = first_reply(&session_id);
    harness.fake.push_all([first_answer(&session_id), reply.begins, reply.streams].concat());
    harness.drained_with(&session_id, "after the late busy").await;
    assert_eq!(timeline_rows(&harness, fed), NOTHING, "no idle since the Stop: that busy may be the stopped run's own");
}

// --- A reconnect clears the run evidence (`parent_busy`) ---

/// Drop the event stream and wait until the session has opened its next one.
async fn reconnect(harness: &Harness) {
    let reconnected = harness.next_stream();
    harness.fake.end_stream();
    reconnected.await;
}

/// The parent at rest after a run's `busy` (its `idle` not yet seen), then the stream dropped and the session reconnected, after the production delay.
async fn reconnected_after_busy(harness: &Harness) -> (Session, String) {
    let session = harness.start().await;
    let session_id = session.session_id();
    harness.fake.push(status(&session_id, "busy"));
    harness.drained_with(&session_id, "before the gap").await;
    reconnect(harness).await;
    (session, session_id)
}

/// a reconnect clears a stale busy: a reply the host never started, after the gap, opens no turn
#[rt::test(paused)]
async fn reconnect_clears_a_stale_busy() {
    let harness = Harness::new();
    let (session, session_id) = reconnected_after_busy(&harness).await;
    // The run whose `busy` came before the gap may have ended in it: its reply to a prompt the server wrote, arriving with no `busy` since, is no evidence
    // of a run that an `idle` will ever settle.
    let reply = first_reply(&session_id);
    harness.fake.push_all(first_answer(&session_id));
    harness.fake.push_all(reply.begins.into_iter().filter(|frame| frame["type"] != "session.status"));
    harness.fake.push_all(reply.streams);
    harness.drained_with(&session_id, "after the gap").await;
    assert_eq!(harness.of_type("turn.started"), NOTHING, "a busy from before the gap opens nothing");
    assert_eq!(reads(&session), ready());
}

/// a reconnect keeps what a live run says after it: a busy after the gap still opens the woken turn
#[rt::test(paused)]
async fn busy_after_a_reconnect_opens_the_turn() {
    let harness = Harness::new();
    let (_session, session_id) = reconnected_after_busy(&harness).await;
    let reply = first_reply(&session_id);
    harness.fake.push_all([first_answer(&session_id), reply.begins, reply.streams].concat());
    harness.wait_for("content.delta").await;
    assert_eq!(harness.turns_of("turn.started"), [FIRST], "the run's own busy after the gap is the evidence");
    harness.fake.push_all([reply.ends, settles(&session_id)].concat());
    harness.wait_for("turn.completed").await;
    assert_eq!(harness.turn_ends(0), ["msg_injected:completed"]);
}

/// after a reconnect, a request list that cannot be read closes no card; one that was read closes what the server forgot
#[rt::test(paused)]
async fn unread_request_list_closes_no_card() {
    let harness = Harness::new();
    let session = session_with_parked_cards(&harness).await;
    harness.fake.runs(&[&session.session_id()]);
    harness.fake.boom_once("GET /permission");
    reconnect(&harness).await;

    harness.wait_for_where("user-input.resolved", |event| event["requestId"] == "que_1").await;
    assert_eq!(closings_of(&harness, "per_1"), NOTHING, "the server never said it forgot the approval");
}

/// after a reconnect, a request asked during the gap is shown, a new child's included; an ask nobody waits on is not
#[rt::test(paused)]
async fn request_asked_during_the_gap_is_shown() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    send(&session, "run it").await;
    harness.fake.sessions.borrow_mut().insert("ses_born".to_owned(), json!({ "id": "ses_born", "directory": "/repo", "parentID": session_id }));
    harness.fake.runs(&[&session_id, "ses_born"]);
    // A status that says nothing is no idle one.
    let statuses = json!({ (session_id.as_str()): { "type": "busy" }, "ses_born": null });
    harness.fake.answer_once("GET /session/status", statuses, 200);
    harness.fake.questions_open.replace(vec![question_ask("que_born", "ses_born")]);
    let open = json!([permission_ask("per_orphan", "ses_idle"), permission_ask("per_gap", &session_id)]);
    let list = harness.fake.hold("GET /permission", move |_| answer(open, 200));
    reconnect(&harness).await;
    list.sent().await;
    // Asked while the list is read: the list does not name it, and it is no forgotten one.
    harness.fake.push(asks(permission_ask("per_during", &session_id)));
    harness.wait_for_where("request.opened", |event| event["requestId"] == "per_during").await;
    list.answer();

    harness.wait_for_where("user-input.requested", |event| event["requestId"] == "que_born").await;
    assert_eq!(rows(&harness.of_type("request.opened"), &["requestId"]), ["per_during", "per_gap"]);
    assert_eq!(closings_of(&harness, "per_during"), NOTHING);
    session.respond_to_approval("per_gap", ApprovalDecision::Accept, ApprovalResponseOptions::default()).await.unwrap();
    assert_eq!(harness.fake.body_of("POST", "/permission/per_gap/reply"), json!({ "reply": "once" }));
}

// --- A request after an interrupt: shown while its asker waits, answered once it is gone ---

/// A turn that launched a child in the background, then the user's Stop. The fake server kills nothing, so what the test lists in `GET /permission`,
/// `GET /question` and `GET /session/status` afterwards is what the real one would say: whether the abort reached the asker.
async fn stopped_after_launching(harness: &Harness, runtime_mode: RuntimeMode) -> (Session, String) {
    let session = harness.start_with(StartOpenCodeSessionInput { runtime_mode, ..harness.input() }).await.unwrap();
    let session_id = session.session_id();
    let sent = send(&session, "delegate it").await;
    harness.fake.push_all(launched(&session_id, BACKGROUND));
    harness.wait_for_where("task.started", |event| event["agentId"] == "ses_bg").await;
    session.interrupt_turn(Some(&sent)).await.unwrap();
    assert_eq!(reads(&session).1, None);
    (session, session_id)
}

/// Waits for the reply `request_id` gets on the wire, or for its card.
async fn answered_or_shown(harness: &Harness, kind: &str, request_id: &str, route: &str) {
    let moved = || harness.fake.find("POST", route).is_some() || !harness.for_request(kind, request_id).is_empty();
    harness.until(route, || moved().then_some(())).await;
}

/// after a Stop, a question from a child the abort never reached is shown on no turn, and its answer reaches the server
#[rt::test(paused)]
async fn surviving_childs_question_is_shown() {
    let harness = Harness::new();
    let (session, _) = stopped_after_launching(&harness, RuntimeMode::ApprovalRequired).await;
    // The child runs on: the server still lists its question, and its session is busy.
    harness.fake.questions_open.replace(vec![question_ask("que_survivor", "ses_bg")]);
    harness.fake.runs(&["ses_bg"]);
    harness.fake.push(questions(question_ask("que_survivor", "ses_bg")));

    let asked = harness.wait_for("user-input.requested").await;
    assert_eq!(asked["requestId"], "que_survivor");
    assert_eq!(asked.get("turnId"), None, "a child's question rides no turn");
    let host = create_host_ingestion();
    host.ingest(&harness.events(0)).await.unwrap();
    let pending: Vec<String> = host.fold().pending.user_inputs.iter().map(|input| input.request_id.clone()).collect();
    assert_eq!(pending, ["que_survivor"], "the card is up");

    let fed = harness.mark();
    session.respond_to_user_input("que_survivor", answers(json!({ "question-0-file": "a.ts" }))).await.unwrap();
    assert_eq!(harness.fake.body_of("POST", "/question/que_survivor/reply"), json!({ "answers": [["a.ts"]] }));
    assert_eq!(harness.wait_for("user-input.resolved").await["requestId"], "que_survivor");
    host.ingest(&harness.events(fed)).await.unwrap();
    assert!(host.fold().pending.user_inputs.is_empty(), "answered");
}

/// after a Stop, a live asker's approval is shown (on the turn running then, none here) and answered on its reply route
#[rt::test(paused)]
async fn live_askers_approval_is_shown() {
    let harness = Harness::new();
    let (session, _) = stopped_after_launching(&harness, RuntimeMode::ApprovalRequired).await;
    harness.fake.permissions_open.replace(vec![permission_ask("per_survivor", "ses_bg")]);
    harness.fake.runs(&["ses_bg"]);
    harness.fake.push(asks(permission_ask("per_survivor", "ses_bg")));

    let opened = harness.wait_for("request.opened").await;
    let fields = ["requestId", "turnId", "payload.requestType"];
    assert_eq!(rows(&[opened], &fields), ["per_survivor:undefined:command_execution_approval"]);
    session.respond_to_approval("per_survivor", ApprovalDecision::Accept, ApprovalResponseOptions::default()).await.unwrap();
    assert_eq!(harness.fake.body_of("POST", "/permission/per_survivor/reply"), json!({ "reply": "once" }));
    let resolved = harness.wait_for("request.resolved").await;
    assert_eq!(rows(&[resolved], &["requestId", "payload.decision"]), ["per_survivor:accept"]);
}

/// after a Stop, a request whose asker the abort ended is rejected on the wire and writes no card, nor a row when it closes
#[rt::test(paused)]
async fn ended_askers_request_is_rejected() {
    let harness = Harness::new();
    let (_session, session_id) = stopped_after_launching(&harness, RuntimeMode::ApprovalRequired).await;
    // 1.18.32 drops an interrupted ask from its lists (`Permission.ask` awaits under `ensuring`): the frames of the aborted run's last asks reach the
    // stream late. Unlisted is enough, whatever the asker's session runs now.
    harness.fake.runs(&["ses_bg"]);
    harness.fake.push(asks(permission_ask("per_late", &session_id)));
    harness.fake.push(questions(question_ask("que_late", "ses_bg")));

    answered_or_shown(&harness, "request.opened", "per_late", "/permission/per_late/reply").await;
    assert_eq!(harness.fake.body_of("POST", "/permission/per_late/reply"), json!({ "reply": "reject" }));
    answered_or_shown(&harness, "user-input.requested", "que_late", "/question/que_late/reject").await;
    assert!(harness.fake.find("POST", "/question/que_late/reject").is_some());
    harness.fake.push(frame("permission.replied", &session_id, json!({ "requestID": "per_late", "reply": "reject" })));
    harness.fake.push(frame("question.rejected", "ses_bg", json!({ "requestID": "que_late" })));
    harness.drained_with(&session_id, "after the late asks").await;
    for kind in ["request.opened", "user-input.requested", "request.resolved", "user-input.resolved"] {
        for id in ["per_late", "que_late"] {
            assert_eq!(harness.for_request(kind, id), NOTHING, "no {kind} for an ask nobody waits on");
        }
    }
}

/// after a Stop, a request answered elsewhere while the server is asked about it is dropped: no card, no row, nothing sent
#[rt::test(paused)]
async fn request_answered_elsewhere_is_dropped() {
    let harness = Harness::new();
    let (_session, session_id) = stopped_after_launching(&harness, RuntimeMode::ApprovalRequired).await;
    harness.fake.runs(&["ses_bg"]);
    let list = harness.fake.hold("GET /permission", |_| answer(json!([permission_ask("per_elsewhere", "ses_bg")]), 200));
    harness.fake.push(asks(permission_ask("per_elsewhere", "ses_bg")));
    list.sent().await;
    // Another client answers it while the list is read; the list still names it.
    harness.fake.push(frame("permission.replied", "ses_bg", json!({ "requestID": "per_elsewhere", "reply": "once" })));
    harness.drained_with(&session_id, "after the answer elsewhere").await;
    list.answer();
    // A later ask whose asker is gone: its reject is sent after that judgement ended.
    harness.fake.push(questions(question_ask("que_after", "ses_bg")));
    harness.wait_for_request("POST", "/question/que_after/reject").await;
    for kind in ["request.opened", "request.resolved"] {
        assert_eq!(harness.for_request(kind, "per_elsewhere"), NOTHING, "no {kind} for a request someone else answered");
    }
    assert_eq!(harness.fake.find("POST", "/permission/per_elsewhere/reply"), None, "nothing sent for it");
}

/// after a Stop, an older server's orphan (still listed, its session idle) is rejected too, and shown nowhere
#[rt::test(paused)]
async fn older_servers_orphan_is_rejected() {
    let harness = Harness::new();
    let (_session, session_id) = stopped_after_launching(&harness, RuntimeMode::ApprovalRequired).await;
    // Fixture 06 (1.18.5): the aborted run's ask stays in `GET /permission`, and nothing runs.
    harness.fake.permissions_open.replace(vec![permission_ask("per_orphan", &session_id)]);
    harness.fake.push(asks(permission_ask("per_orphan", &session_id)));
    answered_or_shown(&harness, "request.opened", "per_orphan", "/permission/per_orphan/reply").await;
    assert_eq!(harness.fake.body_of("POST", "/permission/per_orphan/reply"), json!({ "reply": "reject" }));
    assert_eq!(harness.of_type("request.opened"), NOTHING);
}

/// a request that arrives while the Stop's abort is in flight is judged after it: an asker the abort ended gets no card on the stopped turn
#[rt::test(paused)]
async fn request_during_the_abort_is_judged_after_it() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = send(&session, "run it").await;
    // Until the abort answers, the ask's run is alive; the abort ends it, and it drops out of the server's lists.
    harness.fake.permissions_open.replace(vec![permission_ask("per_inflight", &session_id)]);
    harness.fake.runs(&[&session_id]);
    let abort = harness.fake.hold(format!("POST /session/{session_id}/abort"), |fake| {
        fake.permissions_open.borrow_mut().clear();
        fake.runs(&[]);
        answer(json!(true), 200)
    });
    let stopping = session.interrupt_turn(Some(&sent));
    abort.sent().await;
    harness.fake.push(asks(permission_ask("per_inflight", &session_id)));
    harness.drained_with(&session_id, "during the abort").await;
    assert_eq!(harness.of_type("request.opened"), NOTHING, "no card while the abort may still end its asker");
    assert_eq!(harness.fake.find("GET", "/permission"), None, "nor a question to the server before the abort is over");

    abort.answer();
    stopping.await.unwrap();
    let rejected = harness.wait_for_request("POST", "/permission/per_inflight/reply").await;
    assert_eq!(rejected.body, Some(json!({ "reply": "reject" })));
    assert_eq!(harness.of_type("request.opened"), NOTHING);
    assert_eq!(harness.first("turn.aborted")["turnId"], sent);
}

/// a request that arrives once the next turn is sent, before its run says busy, is judged too: the stopped run's leftover is no card on the new turn
#[rt::test(paused)]
async fn leftover_request_is_no_card_on_the_new_turn() {
    let harness = Harness::new();
    let (session, session_id) = stopped_after_launching(&harness, RuntimeMode::ApprovalRequired).await;
    let next = send(&session, "try again").await;
    harness.fake.push(asks(permission_ask("per_leftover", &session_id)));
    answered_or_shown(&harness, "request.opened", "per_leftover", "/permission/per_leftover/reply").await;
    assert_eq!(harness.fake.body_of("POST", "/permission/per_leftover/reply"), json!({ "reply": "reject" }));
    assert_eq!(harness.of_type("request.opened"), NOTHING);
    assert_eq!(reads(&session).1, Some(next), "the new turn runs on");
}

/// an ask that arrives while the Stop withdraws the parked cards is held too: judged after the abort, no card on the stopped turn
#[rt::test(paused)]
async fn ask_during_the_withdrawal_is_held() {
    let harness = Harness::new();
    let session = session_with_parked_cards(&harness).await;
    let session_id = session.session_id();
    // The Stop's first step answers each parked card on the wire: hold the first answer, and ask meanwhile. Until the abort that follows, the asker waits
    // (listed, its run busy); the abort ends it.
    harness.fake.permissions_open.replace(vec![permission_ask("per_during_settle", &session_id)]);
    harness.fake.runs(&[&session_id]);
    let ends = |fake: &FakeOpenCode| {
        fake.permissions_open.borrow_mut().clear();
        fake.runs(&[]);
        answer(json!(true), 200)
    };
    harness.fake.hold(format!("POST /session/{session_id}/abort"), ends).answer();
    let withdrawal = harness.fake.hold("POST /permission/per_1/reply", |_| answer(json!(true), 200));
    let stopping = session.interrupt_turn(None);
    withdrawal.sent().await;
    harness.fake.push(asks(permission_ask("per_during_settle", &session_id)));
    harness.drained_with(&session_id, "while the cards are withdrawn").await;
    assert_eq!(harness.for_request("request.opened", "per_during_settle"), NOTHING, "no card while the Stop is under way");
    assert_eq!(harness.fake.find("GET", "/permission"), None, "nor a question to the server before its abort");

    withdrawal.answer();
    stopping.await.unwrap();
    let rejected = harness.wait_for_request("POST", "/permission/per_during_settle/reply").await;
    assert_eq!(rejected.body, Some(json!({ "reply": "reject" })));
    let opened = rows(&harness.of_type("request.opened"), &["requestId"]);
    assert_eq!(opened, ["per_1"], "the parked card only, never one for the ended asker");
}

/// after a prompt admission fails and aborts the session, a request is judged as after a Stop: the aborted run's is rejected, a live asker's shown
#[rt::test(paused)]
async fn requests_after_a_failed_admission_are_judged() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    // Accepted, but its message never shows and the session reads idle: machine (3) gives up after five attempts, aborts the session and fails the turn.
    let sent = send(&session, "run it").await;
    assert_eq!(harness.wait_for_end(&sent).await["payload"]["state"], "failed");
    assert!(harness.fake.find("POST", &format!("/session/{session_id}/abort")).is_some(), "the admission's abort");
    assert_eq!(harness.fake.count("GET", &format!("/message/{sent}")), 5);

    // The aborted run's last ask, late: no longer listed.
    harness.fake.push(asks(permission_ask("per_after_admission", &session_id)));
    answered_or_shown(&harness, "request.opened", "per_after_admission", "/permission/per_after_admission/reply").await;
    assert_eq!(harness.fake.body_of("POST", "/permission/per_after_admission/reply"), json!({ "reply": "reject" }));
    // A run the abort never reached, asking: listed, its session busy.
    harness.fake.permissions_open.replace(vec![permission_ask("per_live", &session_id)]);
    harness.fake.runs(&[&session_id]);
    harness.fake.push(asks(permission_ask("per_live", &session_id)));
    harness.wait_for("request.opened").await;
    assert_eq!(rows(&harness.of_type("request.opened"), &["requestId"]), ["per_live"]);
}

/// a Stop that begins and ends while the server is asked about a held request makes that answer stale: it asks again
#[rt::test(paused)]
async fn stop_during_a_requests_judgement_makes_it_stale() {
    let harness = Harness::new();
    let (session, session_id) = stopped_after_launching(&harness, RuntimeMode::ApprovalRequired).await;
    // Before the second Stop the asker waits (listed, its session busy); that Stop's abort ends it.
    harness.fake.runs(&["ses_bg"]);
    let ends = |fake: &FakeOpenCode| {
        fake.runs(&[]);
        answer(json!(true), 200)
    };
    harness.fake.hold(format!("POST /session/{session_id}/abort"), ends).answer();
    let list = harness.fake.hold("GET /permission", |_| answer(json!([permission_ask("per_quick", "ses_bg")]), 200));
    harness.fake.push(asks(permission_ask("per_quick", "ses_bg")));
    list.sent().await;
    // The whole second Stop happens while the list is read: no interrupt is under way by the time the (stale) answer lands.
    session.interrupt_turn(None).await.unwrap();
    list.answer();
    answered_or_shown(&harness, "request.opened", "per_quick", "/permission/per_quick/reply").await;
    let replied = harness.fake.body_of("POST", "/permission/per_quick/reply");
    assert_eq!(replied, json!({ "reply": "reject" }), "asked again after that Stop: its asker is gone");
    assert_eq!(harness.for_request("request.opened", "per_quick"), NOTHING, "no card for an asker the Stop ended while it was being judged");
}

/// after a Stop, a request the server cannot say anything about is shown: the user answers it, never a reject on their behalf
#[rt::test(paused)]
async fn request_the_server_cannot_judge_is_shown() {
    let harness = Harness::new();
    let _stopped = stopped_after_launching(&harness, RuntimeMode::ApprovalRequired).await;
    harness.fake.boom_once("GET /permission");
    harness.fake.boom_once("GET /session/status");
    harness.fake.push(asks(permission_ask("per_unknown", "ses_bg")));
    answered_or_shown(&harness, "request.opened", "per_unknown", "/permission/per_unknown/reply").await;
    assert_eq!(harness.first("request.opened")["requestId"], "per_unknown");
    assert_eq!(harness.fake.find("POST", "/permission/per_unknown/reply"), None, "nothing answered for the user");
}

/// full access: a live asker's request after a Stop is answered once, as any; a reply the server refuses shows the card once
#[rt::test(paused)]
async fn full_access_answers_a_live_asker_once() {
    let harness = Harness::new();
    let _stopped = stopped_after_launching(&harness, RuntimeMode::FullAccess).await;
    harness.fake.permissions_open.replace(vec![permission_ask("per_auto", "ses_bg"), permission_ask("per_refused", "ses_bg")]);
    harness.fake.runs(&["ses_bg"]);
    harness.fake.push(asks(permission_ask("per_auto", "ses_bg")));
    let auto = harness.wait_for_request("POST", "/permission/per_auto/reply").await;
    assert_eq!(auto.body, Some(json!({ "reply": "once" })), "never always: full access answers once");

    harness.fake.boom_once("POST /permission/per_refused/reply");
    harness.fake.push(asks(permission_ask("per_refused", "ses_bg")));
    assert_eq!(harness.wait_for("request.opened").await["requestId"], "per_refused");
    assert_eq!(harness.fake.count("POST", "/permission/per_refused/reply"), 1, "the card, not a second automatic reply");
    assert_eq!(rows(&harness.of_type("request.opened"), &["requestId"]), ["per_refused"]);
}

/// full access: an automatic reply the server refuses falls back to the card while a turn runs
#[rt::test(paused)]
async fn refused_automatic_reply_falls_back_to_the_card() {
    let harness = Harness::new();
    let session = harness.start_with(StartOpenCodeSessionInput { runtime_mode: RuntimeMode::FullAccess, ..harness.input() }).await.unwrap();
    let sent = send(&session, "run it").await;
    harness.fake.boom_once("POST /permission/per_refused/reply");
    harness.fake.push(asks(permission_ask("per_refused", &session.session_id())));
    let opened = harness.wait_for("request.opened").await;
    assert_eq!(opened["requestId"], "per_refused");
    assert_eq!(opened["turnId"], sent, "on the running turn");
    assert_eq!(reads(&session).1, Some(sent));
}

// --- Model and question contracts ---

/// malformed model selections fail before opening or submitting a turn
#[rt::test(paused)]
async fn malformed_model_selections_fail() {
    let harness = Harness::new();
    let session = harness.start().await;
    for model in ["bare-model", "/leading", "trailing/", ""] {
        let model_selection = Some(ModelSelection { model: model.to_owned(), ..Default::default() });
        rejects(session.send_turn(SendTurnInput { model_selection, ..turn("hi") }).await, "provider/model");
    }
    assert_eq!(harness.fake.find("POST", "/prompt_async"), None);
    assert!(harness.of_type("turn.started").is_empty());
    stop(&session, "test").await;
}

/// answers prefer question ids, then headers, then question text, preserving multiple selections
#[rt::test(paused)]
async fn answers_prefer_ids_then_headers_then_text() {
    let harness = Harness::new();
    let session = harness.start().await;
    send(&session, "ask me").await;
    let asked = json!([
        { "question": "Which colour?", "header": "Colour Preference", "options": [] },
        { "question": "How many?", "header": "Count", "options": [], "multiple": true },
        { "question": "Anything else?", "header": "Notes", "options": [] }
    ]);
    harness.fake.push(questions(json!({ "id": "que_1", "sessionID": session.session_id(), "questions": asked })));
    harness.wait_for("user-input.requested").await;
    let given = json!({
        "question-0-colour-preference": "Red",
        "Colour Preference": "Blue",
        "Which colour?": "Green",
        "Count": ["one", "two"],
        "How many?": "three",
        "Anything else?": "done"
    });
    session.respond_to_user_input("que_1", answers(given)).await.unwrap();
    assert_eq!(harness.fake.body_of("POST", "/question/que_1/reply"), json!({ "answers": [["Red"], ["one", "two"], ["done"]] }));
    stop(&session, "test").await;
}

// --- the ancestry probe is capped, and released ---
//
// The server is per project: this thread's `GET /event` also carries other threads' frames, so an ancestry probe must be capped and its map key released.

/// Every timer the session may still hold falls due.
async fn all_timers() {
    rt::time::advance(600_000).await;
}

/// a co-tenant thread's ask is probed ONCE, not polled forever
#[rt::test(paused)]
async fn co_tenants_ask_is_probed_once() {
    let harness = Harness::new();
    harness.start().await;
    // A session that exists on this shared server and has no parent: the walk completes at a root that is not ours, which is a definitive answer.
    harness.fake.has_session("ses_cotenant", "/repo");
    harness.fake.push(bash_ask("per_foreign", "ses_cotenant", &["echo hi"]));
    harness.wait_for_request("GET", "/session/ses_cotenant").await;
    next_turn().await;
    all_timers().await;
    assert_eq!(harness.fake.count("GET", "/session/ses_cotenant"), 1, "a walked foreign root is not retried");
    // And it never became this thread's card.
    assert_eq!(harness.of_type("request.opened"), NOTHING);
}

/// an unreadable session is retried, but the chain is CAPPED
#[rt::test(paused)]
async fn unreadable_session_is_retried_up_to_the_cap() {
    let harness = Harness::new();
    harness.fake.unreadable.replace(vec!["ses_unreadable".to_owned()]);
    harness.start().await;
    // Another way not to know: a parent chain that is a cycle.
    harness.fake.sessions.borrow_mut().insert("ses_loop".to_owned(), json!({ "id": "ses_loop", "parentID": "ses_loop" }));
    // A non-`asked` request frame has a five-probe budget. The backoff schedule is incidental; only real provider requests and eventual termination matter.
    for id in ["ses_unreadable", "ses_loop"] {
        harness.fake.push(frame("permission.replied", id, json!({ "requestID": format!("per_{id}"), "reply": "once" })));
    }
    all_timers().await;
    let probes = || (harness.fake.count("GET", "/session/ses_unreadable"), harness.fake.count("GET", "/session/ses_loop"));
    assert_eq!(probes(), (5, 5), "the unknown outcome is retried, up to the cap");
    all_timers().await;
    assert_eq!(probes(), (5, 5), "no later request survives the cap");
}

/// closing the thread abandons an in-flight ancestry chain
#[rt::test(paused)]
async fn closing_abandons_the_ancestry_chain() {
    let harness = Harness::new();
    harness.fake.unreadable.replace(vec!["ses_gone".to_owned()]);
    let session = harness.start().await;
    harness.fake.push(bash_ask("per_gone", "ses_gone", &["x"]));
    next_turn().await;
    assert_eq!(harness.fake.count("GET", "/session/ses_gone"), 1, "one probe, unknown: the chain waits to retry");
    stop(&session, "test").await;
    all_timers().await;
    assert_eq!(harness.fake.count("GET", "/session/ses_gone"), 1, "a closed session must not keep polling the provider");
}

// --- A card nobody answered is withdrawn ---

/// Every closing row the adapter wrote for one request.
fn closings_of(harness: &Harness, request_id: &str) -> Vec<Value> {
    [harness.for_request("request.resolved", request_id), harness.for_request("user-input.resolved", request_id)].concat()
}

/// A running turn holding one approval and one question, both unanswered.
async fn session_with_parked_cards(harness: &Harness) -> Session {
    let session = harness.start().await;
    let session_id = session.session_id();
    send(&session, "run it").await;
    harness.fake.push(bash_ask("per_1", &session_id, &["sleep 60"]));
    let question = json!({ "question": "Which colour?", "header": "Colour", "options": [{ "label": "Red" }] });
    harness.fake.push(questions(json!({ "id": "que_1", "sessionID": session_id, "questions": [question] })));
    harness.wait_for("request.opened").await;
    harness.wait_for("user-input.requested").await;
    session
}

fn assert_withdrawn_once(harness: &Harness) {
    let approval = closings_of(harness, "per_1");
    assert_eq!(approval.len(), 1, "one closing row per card");
    let withdrawn = json!({ "requestType": "command_execution_approval", "decision": "cancel", "withdrawn": true });
    assert_eq!(approval[0]["payload"], withdrawn, "nobody answered it: 'Request cancelled', never 'Approval resolved'");
    let question = closings_of(harness, "que_1");
    assert_eq!(question.len(), 1, "one closing row per card");
    let withdrawn = json!({ "answers": {}, "withdrawn": true });
    assert_eq!(question[0]["payload"], withdrawn, "nobody answered it: 'Question cancelled', never 'User input submitted'");
}

/// a stop withdraws every parked card, once each
#[rt::test(paused)]
async fn stop_withdraws_every_parked_card() {
    let harness = Harness::new();
    let session = session_with_parked_cards(&harness).await;
    stop(&session, "tab closed").await;
    assert_withdrawn_once(&harness);
    assert_eq!(harness.first("turn.completed")["payload"]["state"], "interrupted");
    assert_eq!(harness.first("session.exited")["payload"]["exitKind"], "graceful");
    assert!(harness.last_of("turn.completed") < harness.last_of("session.exited"));
    let abort = harness.fake.index_of("POST", "/abort").unwrap();
    let children = harness.fake.index_of("GET", "/children");
    assert!(children.is_none_or(|children| abort < children), "abort the parent before reading its children");
}

/// an interrupt withdraws every parked card, once each
#[rt::test(paused)]
async fn interrupt_withdraws_every_parked_card() {
    let harness = Harness::new();
    let session = session_with_parked_cards(&harness).await;
    session.interrupt_turn(None).await.unwrap();
    assert_withdrawn_once(&harness);
    let reject = harness.fake.index_of("POST", "/permission/per_1/reply").unwrap();
    assert!(reject < harness.fake.index_of("POST", "/abort").unwrap(), "release the parked ask before aborting its run");
    stop(&session, "test").await;
    assert_eq!(closings_of(&harness, "per_1").len(), 1, "the stop finds nothing left to close");
}

/// The server went while the event stream connected: the caller has its `ready` session before that session ends and says it closed.
#[rt::test(paused)]
async fn server_gone_during_the_start_ends_the_session_after_it_is_given() {
    let harness = Harness::new();
    harness.kill_server();
    // The adapter starts it on a task of its own: what it finds when it is handed the session.
    let caller = harness.clone();
    let (session, types, closed) = rt::spawn(async move { (caller.start().await, caller.types(), caller.closed.get()) }).await;
    assert_eq!((types.join(" ").as_str(), closed), ("session.started thread.started session.state.changed", 0));
    harness.wait_for("session.exited").await;
    session.closed_signal().await;
    assert_eq!((reads(&session).0.as_str(), harness.closed.get(), harness.released.get()), ("error", 1, 1));
}

/// a dead server withdraws every parked card once, before session.exited
#[rt::test(paused)]
async fn dead_server_withdraws_every_parked_card() {
    let harness = Harness::new();
    session_with_parked_cards(&harness).await;
    harness.kill_server();
    let exited = harness.wait_for("session.exited").await;
    assert_withdrawn_once(&harness);
    assert_eq!(harness.first("turn.completed")["payload"]["state"], "failed");
    assert_eq!(exited["payload"], json!({ "reason": "OpenCode server exited", "recoverable": true, "exitKind": "error" }));
    for kind in ["turn.completed", "request.resolved", "user-input.resolved"] {
        assert!(harness.last_of(kind) < harness.last_of("session.exited"), "{kind} comes before the exit");
    }
    assert_eq!(harness.fake.find("POST", "/abort"), None);
}

/// the user's own answers are never withdrawn, and the server's echo adds no row
#[rt::test(paused)]
async fn own_answers_are_never_withdrawn() {
    let harness = Harness::new();
    let session = session_with_parked_cards(&harness).await;
    let session_id = session.session_id();
    session.respond_to_approval("per_1", ApprovalDecision::Cancel, ApprovalResponseOptions::default()).await.unwrap();
    session.respond_to_user_input("que_1", Map::new()).await.unwrap();
    harness.fake.push(frame("permission.replied", &session_id, json!({ "requestID": "per_1", "reply": "reject" })));
    harness.fake.push(frame("question.rejected", &session_id, json!({ "requestID": "que_1" })));
    harness.drained_with(&session_id, "after the echo").await;
    stop(&session, "test").await;
    let approval = closings_of(&harness, "per_1");
    assert_eq!(approval.len(), 1);
    assert_eq!(approval[0]["payload"], json!({ "requestType": "command_execution_approval", "decision": "cancel" }));
    let question = closings_of(&harness, "que_1");
    assert_eq!(question.len(), 1);
    assert_eq!(question[0]["payload"], json!({ "answers": {} }));
}

// --- Session tools ---

/// The thread's launch, and whether it was revoked.
fn session_tools_launch() -> (OpenCodeSessionToolsLaunch, Rc<Cell<bool>>) {
    let revoked = Rc::new(Cell::new(false));
    let flag = revoked.clone();
    let launch = OpenCodeSessionToolsLaunch {
        server_name: open_code_session_tools_server_name("thread-1"),
        url: "http://127.0.0.1:4711/mcp".to_owned(),
        authorization: "Bearer cred-thread-1-0123456789".to_owned(),
        instructions: "## Orquester\n\nTest toolkit.".to_owned(),
        names: None,
        revoke: Rc::new(move || flag.set(true)),
        bridge: None,
    };
    (launch, revoked)
}

const TOOLS_DENY: &str = "orquester-????????????????_*";

fn permissions(body: &Value) -> Vec<Value> {
    body["permission"].as_array().unwrap().clone()
}

/// session tools: the thread's own server is registered before its session, isolated by its ruleset
#[rt::test(paused)]
async fn session_tools_are_registered_first() {
    let harness = Harness::new();
    let (launch, revoked) = session_tools_launch();
    let name = launch.server_name.clone();
    harness.fake.answer_once("POST /mcp", json!({ name.clone(): { "status": "connected" } }), 200);
    let session = harness.start_with(StartOpenCodeSessionInput { session_tools: Some(launch.clone()), ..harness.input() }).await.unwrap();

    let config = json!({
        "type": "remote",
        "url": launch.url,
        "headers": { "Authorization": launch.authorization },
        "oauth": false,
        "enabled": true,
        // A call may wait for the user (`request_secret`): past the MCP SDK's 60 s default.
        "timeout": 65 * 60 * 1000
    });
    assert_eq!(harness.fake.body_of("POST", "/mcp"), json!({ "name": name, "config": config }));
    assert!(harness.fake.index_of("POST", "/mcp").unwrap() < harness.fake.index_of("POST", "/session").unwrap(), "registered first");

    let rules = permissions(&harness.fake.body_of("POST", "/session"));
    let expected = [
        json!({ "permission": TOOLS_DENY, "pattern": "*", "action": "deny" }),
        json!({ "permission": format!("{name}_*"), "pattern": "*", "action": "allow" }),
    ];
    assert_eq!(rules[rules.len() - 2..], expected);

    send(&session, "hello").await;
    let submit = harness.fake.body_of("POST", "/prompt_async");
    assert!(submit["system"].as_str().unwrap().ends_with(&launch.instructions), "the block rides the per-turn system addendum");
    assert_eq!(submit["parts"], json!([{ "type": "text", "text": "hello" }]), "never the user's parts");

    let disconnect = format!("/mcp/{name}/disconnect");
    harness.fake.answer_once(format!("POST {disconnect}"), json!(true), 200);
    stop(&session, "test").await;
    assert!(revoked.get(), "the credential dies with the session");
    harness.wait_for_request("POST", &disconnect).await;
}

/// session tools: a resumed session gets the isolation rules re-asserted
#[rt::test(paused)]
async fn resumed_session_gets_the_isolation_rules() {
    let harness = Harness::new();
    harness.fake.answer_once("POST /mcp", json!({}), 200);
    harness.fake.has_session("ses_old", "/repo");
    let (launch, _) = session_tools_launch();
    let name = launch.server_name.clone();
    let resume_cursor = Some(json!({ "schemaVersion": 1, "sessionId": "ses_old" }));
    let _session = harness.start_with(StartOpenCodeSessionInput { resume_cursor, session_tools: Some(launch), ..harness.input() }).await.unwrap();
    let rules = rows(&permissions(&harness.fake.body_of("PATCH", "/session/ses_old")), &["permission"]);
    assert_eq!(rules[rules.len() - 2..], [TOOLS_DENY.to_owned(), format!("{name}_*")]);
}

/// session tools: a failed registration costs the tools, never the thread
#[rt::test(paused)]
async fn failed_registration_costs_only_the_tools() {
    let harness = Harness::new();
    harness.fake.answer_once("POST /mcp", json!({ "name": "BadRequest" }), 400);
    let _session = harness.start_with(StartOpenCodeSessionInput { session_tools: Some(session_tools_launch().0), ..harness.input() }).await.unwrap();
    assert!(harness.fake.find("POST", "/session").is_some(), "the session still opened");
}

/// session tools: a thread whose grant failed still sends the deny, and no allow
#[rt::test(paused)]
async fn failed_grant_still_sends_the_deny() {
    let harness = Harness::new();
    let _session = harness.start_with(StartOpenCodeSessionInput { isolate_session_tools: true, ..harness.input() }).await.unwrap();
    assert_eq!(harness.fake.find("POST", "/mcp"), None, "nothing of its own to register");
    let rules = permissions(&harness.fake.body_of("POST", "/session"));
    assert_eq!(rules.last(), Some(&json!({ "permission": TOOLS_DENY, "pattern": "*", "action": "deny" })));
    assert!(!rules.iter().any(|rule| rule["action"] == "allow" && rule["permission"].as_str().unwrap().starts_with("orquester-")));
}

/// Whether a ruleset denies every tool of `remote`.
fn ruled_out(body: &Value) -> bool {
    permissions(body).iter().any(|rule| rule["permission"] == "remote_*" && rule["action"] == "deny")
}

/// The instance lists `remote` and `remote_api`, and answers the next disconnect of `remote` so. `remote_*` would also hide `remote_api`'s tools:
/// `remote` is denied by its disconnect alone.
fn instance(harness: &Harness, disconnects: bool) {
    harness.fake.answer_once("GET /mcp", json!({ "remote": { "status": "connected" }, "remote_api": { "status": "connected" } }), 200);
    let (body, code) = if disconnects { (json!(true), 200) } else { (json!({ "name": "UnknownError" }), 500) };
    harness.fake.answer_once("POST /mcp/remote/disconnect", body, code);
}

async fn denying_remote(harness: &Harness) -> Session {
    let denied_mcp_servers = vec!["remote".to_owned()];
    harness.start_with(StartOpenCodeSessionInput { isolate_session_tools: true, denied_mcp_servers, ..harness.input() }).await.unwrap()
}

/// session tools: a denial by disconnect alone (an overlapping name) is re-asserted at every turn start, and ruled once it cannot be
#[rt::test(paused)]
async fn denial_by_disconnect_is_reasserted() {
    let harness = Harness::new();
    instance(&harness, true);
    let session = denying_remote(&harness).await;
    assert!(!ruled_out(&harness.fake.body_of("POST", "/session")), "exact: no over-wide rule while the disconnect holds");
    let disconnects = || harness.fake.count("POST", "/mcp/remote/disconnect");
    assert_eq!(disconnects(), 1);

    // Something on the shared instance reconnected it: the next turn start disconnects it again.
    instance(&harness, true);
    send(&session, "hello").await;
    assert_eq!(disconnects(), 2);
    let path = format!("/session/{}", session.session_id());
    assert_eq!(harness.fake.find("PATCH", &path), None, "nothing else to send");

    // A disconnect that fails now: the rule rides the session's ruleset after all (fail closed).
    instance(&harness, false);
    send(&session, "and again").await;
    assert_eq!(disconnects(), 3);
    assert!(ruled_out(&harness.fake.body_of("PATCH", &path)), "the denied server's tools are ruled out");
}

/// session tools: a rule whose send failed is not taken as sent: the next turn start sends it again
#[rt::test(paused)]
async fn unsent_rule_is_sent_again() {
    let harness = Harness::new();
    instance(&harness, true);
    let session = denying_remote(&harness).await;
    let path = format!("/session/{}", session.session_id());
    // The disconnect fails, and so does sending the rule: the turn fails, nothing is recorded.
    instance(&harness, false);
    harness.fake.answer_once(format!("PATCH {path}"), json!({ "name": "UnknownError" }), 500);
    assert!(session.send_turn(turn("hello")).await.is_err());
    assert_eq!(harness.fake.find("POST", "/prompt_async"), None, "never run undenied");
    // Still undisconnectable at the next turn start: the rule is sent again, and this time it lands.
    instance(&harness, false);
    send(&session, "again").await;
    let patches = harness.fake.sent("PATCH", &path);
    assert_eq!(patches.len(), 2);
    assert!(ruled_out(patches[1].body.as_ref().unwrap()));
}

/// session tools: stop waits for the pending disconnect before a relaunch can proceed
#[rt::test(paused)]
async fn stop_waits_for_the_disconnect() {
    let harness = Harness::new();
    harness.fake.answer_once("POST /mcp", json!({}), 200);
    let (launch, _) = session_tools_launch();
    let disconnect = harness.fake.hold(format!("POST /mcp/{}/disconnect", launch.server_name), |_| answer(json!(true), 200));
    let session = harness.start_with(StartOpenCodeSessionInput { session_tools: Some(launch), ..harness.input() }).await.unwrap();
    let stopping = session.stop(OpenCodeStopInput::new("restart", true));
    disconnect.sent().await;
    next_turn().await;
    assert!(!stopping.is_settled(), "the stop waits for its disconnect");
    disconnect.answer();
    stopping.await;
}

/// without session tools nothing is registered and the ruleset is unchanged
#[rt::test(paused)]
async fn without_session_tools_nothing_is_registered() {
    let harness = Harness::new();
    let session = harness.start().await;
    assert_eq!(harness.fake.find("POST", "/mcp"), None);
    let rules = permissions(&harness.fake.body_of("POST", "/session"));
    assert!(!rules.iter().any(|rule| rule["permission"].as_str().unwrap().starts_with("orquester")));
    send(&session, "hello").await;
    assert!(!harness.fake.body_of("POST", "/prompt_async")["system"].to_string().contains("## Orquester"));
}

// --- Beyond the TS file: a recycle's silent detach, and the snapshot ---

/// An idle session is let go of silently; a busy one refuses.
#[rt::test(paused)]
async fn detach_for_recycle_is_silent() {
    let harness = Harness::new();
    let session = harness.start().await;
    let before = harness.types();
    assert!(session.detach_for_recycle());
    assert!(!session.detach_for_recycle());
    stop(&session, "late").await;
    assert_eq!(harness.types(), before);
    assert_eq!((harness.released.get(), harness.closed.get()), (1, 1));

    let harness = Harness::new();
    let session = harness.start().await;
    send(&session, "hi").await;
    assert!(!session.detach_for_recycle());
}

/// A cycle in the session tree is walked once by a Stop.
#[rt::test(paused)]
async fn stop_walks_a_cycle_once() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = send(&session, "delegate it").await;
    harness.fake.children.replace(vec![json!({ "id": "ses_child" }), json!({ "id": session_id })]);
    session.interrupt_turn(Some(&sent)).await.unwrap();
    assert_eq!(harness.fake.paths_after(0, "POST", "/abort"), [format!("/session/{session_id}/abort"), "/session/ses_child/abort".to_owned()]);
    assert!(session.is_idle_for_recycle());
}

/// a stored message whose parts are no list costs its parts, never the history
#[rt::test(paused)]
async fn a_message_whose_parts_are_no_list_costs_its_parts() {
    let harness = Harness::new();
    let session = harness.start().await;
    let (mut prompt, mut reply) = (message("p1", "user"), message("a1", "assistant"));
    (prompt["parts"], reply["parts"]) = (json!(5), json!([{ "type": "text", "text": "a1" }]));
    harness.fake.messages.replace(vec![prompt, reply]);
    let snapshot = session.read_thread().await.unwrap();
    let turns: Vec<(&str, usize)> = snapshot.turns.iter().map(|turn| (turn.id.as_str(), turn.items.len())).collect();
    assert_eq!(turns, [("p1", 1), ("a1", 2)]);
}

/// `readThread`: a prompt rides its first answer, and one nobody answered is a turn of its own.
#[rt::test(paused)]
async fn snapshot_keys_turns_on_assistant_messages() {
    let harness = Harness::new();
    let session = harness.start().await;
    let said = |id: &str, role: &str, parent: Option<&str>| {
        let mut entry = message(id, role);
        if let Some(parent) = parent {
            entry["info"]["parentID"] = parent.into();
        }
        entry["parts"] = json!([{ "type": "text", "text": id }]);
        entry
    };
    let messages = vec![said("p1", "user", None), said("a1", "assistant", Some("p1")), said("a2", "assistant", Some("p1")), said("p2", "user", None)];
    harness.fake.messages.replace(messages);
    let snapshot = session.read_thread().await.unwrap();
    let turns: Vec<(&str, usize)> = snapshot.turns.iter().map(|turn| (turn.id.as_str(), turn.items.len())).collect();
    assert_eq!(turns, [("a1", 4), ("a2", 2), ("p2", 2)]);
}
