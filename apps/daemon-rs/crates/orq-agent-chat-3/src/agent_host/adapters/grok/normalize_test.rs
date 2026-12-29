//! Port of apps/daemon/src/agent-host/adapters/grok/normalize.test.ts
//!
//! Normaliser tests on synthetic frames: a late update of a finished call, and the `spawn_subagent` tool's edge cases the captures do not reach.
//!
//! Every synthetic frame follows the shape EVERY captured tool call has (`apps/daemon/test/fixtures/grok/`): a `tool_call` whose `title` and
//! `_meta["x.ai/tool"].name` are the tool's name and whose `rawInput` is the model's own arguments, a status-less `tool_call_update` that rewrites
//! the title and the input (`{variant, …}`), and a terminal `tool_call_update` carrying `content` (what the model reads) and a `rawOutput` tagged by
//! `type`. The subagent frames themselves (`spawn_subagent`'s launches and answers, the poll and kill answers, `subagent_*` and
//! `_x.ai/task_completed`) are the shapes fixtures 15–23 captured on 2026-09-25 (`subagent_replay_test.rs` replays those files whole), and the
//! kill's `already_exited` outcome the shape fixture 27 captured on 2026-09-26 (`work_replay_test.rs`).
use crate::grok_rows::{TurnCursor, activity_payload, agent_rows, completed_item, grok_normalizer, item_rows, only, statuses, stop, table, turn_cursor, with};
use orq_adapter_grok_2::agent_host::adapters::grok::background_tasks::BackgroundTaskRun;
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::{GrokNormalizer, GrokStopNotes, GrokTurnOutcome};
use orq_adapter_grok_3::agent_host::adapters::grok::mcp_apps::{GrokMcpAppCall, grok_mcp_app_call_of, with_grok_mcp_app};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    McpAppReference, RuntimeEvent, html_render_reference_of_activity_payload, mcp_app_reference_of_activity_payload, slim_activity_payload,
};
use orq_html_preview_1::agent_host::adapters::grok::fixtures::{agent_frames, read_capture};
use rt::json;
use serde_json::{Value, json};
use std::cell::Cell;

const SESSION: &str = "01a0c1a7-1185-7171-9447-3aa38569088c";

fn normalizer() -> GrokNormalizer {
    normalizer_on(&turn_cursor(Some("turn-1")))
}
fn normalizer_on(turn: &TurnCursor) -> GrokNormalizer {
    let created = grok_normalizer("thread-1", SESSION, turn.clone());
    created.begin_turn();
    created
}

fn frame(update: Value) -> Value {
    json!({ "sessionId": SESSION, "update": update, "_meta": { "promptId": "prompt-1" } })
}

/// One ACP frame of the parent session.
fn acp(grok: &GrokNormalizer, update: Value) -> Vec<RuntimeEvent> {
    grok.handle_session_update(&frame(update))
}

/// The `task.started` and `task.completed` rows.
fn task_rows(events: &[RuntimeEvent]) -> Vec<Value> {
    let mut rows = agent_rows(events);
    rows.retain(|row| row["type"] == "task.started" || row["type"] == "task.completed");
    rows
}

/// The `session/update` frames of one captured call, verbatim.
fn captured_call(file: &str, tool_call_id: &str) -> Vec<Value> {
    let frames = agent_frames(&read_capture(file)).into_iter().filter(|frame| frame.method.as_deref() == Some("session/update"));
    frames.map(|frame| frame.params.unwrap()).filter(|params| params["update"]["toolCallId"] == tool_call_id).collect()
}

fn handle_all(grok: &GrokNormalizer, frames: &[Value]) -> Vec<RuntimeEvent> {
    frames.iter().flat_map(|params| grok.handle_session_update(params)).collect()
}

// --- A late update of a finished call ---

const ECHO_CALL: &str = "call-a7c3bfe8-967c-4ffe-916f-749b3b6da4c2-0";

/// Fixture 03b's `echo hi` call, folded to its end.
fn echo_completed() -> GrokNormalizer {
    let grok = normalizer();
    let events = handle_all(&grok, &captured_call("03b-bash-output-accumulation.ndjson", ECHO_CALL));
    assert_eq!(only(&events, "item.completed").len(), 1, "the captured call completes once");
    grok
}

fn text_chunk(text: &str) -> Value {
    json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } })
}

/// a restated end the CLI already sent emits nothing — the open bubble stays open
#[test]
fn a_restated_end_emits_nothing() {
    let grok = echo_completed();
    acp(&grok, text_chunk("Done: it printed hi."));
    let late = acp(&grok, json!({ "sessionUpdate": "tool_call_update", "toolCallId": ECHO_CALL, "status": "completed" }));
    assert_eq!(late, [], "a second tool.completed row, and a closed assistant segment, before this");
    let closing: Vec<Value> = grok.end_turn().iter().map(json::to_value).collect();
    assert_eq!(
        table(&closing, &["type", "payload.itemType"]),
        json!([["item.completed", "assistant_message"]]),
        "the bubble the restatement used to close is still the turn's to close"
    );
}

/// a CLI end after the adapter's own close still lands — once: it is the call's first real end
#[test]
fn a_cli_end_after_the_adapters_close_lands_once() {
    let grok = normalizer();
    let ends = |events: Vec<RuntimeEvent>| statuses(&events.iter().map(json::to_value).collect::<Vec<_>>());
    acp(&grok, json!({ "sessionUpdate": "tool_call", "toolCallId": "call-x", "title": "read_file", "rawInput": {} }));
    assert_eq!(ends(grok.fail_open_tools("Stopped.")), json!([["item.completed", "call-x", "failed"]]), "the adapter's own close");
    let end = json!({ "sessionUpdate": "tool_call_update", "toolCallId": "call-x", "status": "completed" });
    assert_eq!(ends(acp(&grok, end.clone())), json!([["item.completed", "call-x", "completed"]]), "the CLI's end lands");
    assert_eq!(acp(&grok, end), [], "…and only once");
}

// --- spawn_subagent → the roster ---

/// The vendor block of `spawn_subagent`. `kind` is not captured for this tool; `other` is in the CLI's kind vocabulary and nothing reads it.
fn spawn_tool() -> Value {
    json!({ "version": 1, "name": "spawn_subagent", "kind": "other", "namespace": "grok_build", "label": "Spawn Subagent", "read_only": false })
}

/// Subagent ids are UUIDv7 ("Subagent id must be a UUIDv7", the CLI's own message).
const SUB_A: &str = "01a0c1a9-7b2e-7c3d-8e4f-0123456789ab";
const SUB_B: &str = "01a0c1aa-1111-7222-8333-444455556666";
/// A background shell's id: the CLI's task ids are UUIDv7 too (fixture 11's starts `01a0c1a7`).
const SHELL: &str = "01a0c1a7-3335-7fc3-894b-56f0bb60a6db";

fn spawn_start(call_id: &str, input: Value) -> Value {
    json!({
        "sessionUpdate": "tool_call",
        "toolCallId": call_id,
        "title": "spawn_subagent",
        "rawInput": input,
        "_meta": { "x.ai/tool": spawn_tool() },
    })
}

fn spawn_end(call_id: &str, status: &str, text: &str, raw_output: Option<Value>) -> Value {
    let mut update = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": call_id,
        "status": status,
        "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
    });
    if let Some(raw_output) = raw_output {
        update["rawOutput"] = raw_output;
    }
    update
}

/// The one agent a launch starts (or reopens).
fn started_by(grok: &GrokNormalizer, call_id: &str, input: Value) -> Value {
    let mut started = only(&acp(grok, spawn_start(call_id, input)), "task.started");
    assert_eq!(started.len(), 1, "the launch starts an agent");
    started.remove(0)
}

/// The agent's end row, if the frame ended it.
fn ended_by(grok: &GrokNormalizer, end: Value) -> Vec<Value> {
    only(&acp(grok, end), "task.completed")
}

/// The foreground completion tag: the child ran to its end (`SubagentCompletedOutput`).
fn completion(subagent_id: Option<&str>) -> Option<Value> {
    let mut tag = json!({ "type": "SubagentCompleted" });
    if let Some(id) = subagent_id {
        tag["subagent_id"] = id.into();
    }
    Some(tag)
}

/// A spawn's text answer: a background launch's, or a foreground one the CLI moved to the background ("Subagent took longer than the foreground
/// budget and was moved to the background…", the binary's own string). T3's tests name the `Text` shape; not captured here.
fn text_answer(subagent_id: &str, lead: &str) -> Option<Value> {
    Some(json!({ "type": "Text", "text": format!("{lead}\nsubagent_id: {subagent_id}\ntype: general-purpose\ndescription: run tests") }))
}

const STARTED: &str = "Subagent started.";

fn background_input() -> Value {
    json!({ "prompt": "p", "description": "run tests", "background": true })
}

/// A background launch whose call already answered with the subagent's id.
fn background_launched(grok: &GrokNormalizer) {
    acp(grok, spawn_start("call-bg", background_input()));
    acp(grok, spawn_end("call-bg", "completed", STARTED, text_answer(SUB_B, STARTED)));
}

/// One `get_command_or_subagent_output` call, answered: its `raw_type` answer holds a `Result`, or a `MultiResult` for several ids (T3's reader).
fn answer(grok: &GrokNormalizer, results: Value, raw_type: &str, call_status: &str) -> Vec<RuntimeEvent> {
    thread_local!(static POLLS: Cell<u32> = const { Cell::new(0) });
    let count = POLLS.with(|polls| {
        polls.set(polls.get() + 1);
        polls.get()
    });
    let tool_call_id = format!("call-poll-{count}");
    let results = results.as_array().unwrap();
    let title = "get_command_or_subagent_output";
    acp(
        grok,
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": tool_call_id,
            "title": title,
            "rawInput": { "task_ids": results.iter().map(|result| result["task_id"].clone()).collect::<Value>() },
            "_meta": { "x.ai/tool": {
                "version": 1, "name": title, "kind": "read", "namespace": "grok_build", "label": "Task Output", "read_only": true,
            } },
        }),
    );
    let raw_output = match results.as_slice() {
        [result] => json!({ "type": raw_type, "Result": result }),
        results => json!({ "type": raw_type, "MultiResult": { "results": results } }),
    };
    acp(
        grok,
        json!({ "sessionUpdate": "tool_call_update", "toolCallId": tool_call_id, "status": call_status, "content": [], "rawOutput": raw_output }),
    )
}
fn poll(grok: &GrokNormalizer, results: Value) -> Vec<RuntimeEvent> {
    answer(grok, results, "TaskOutput", "completed")
}
fn kill(grok: &GrokNormalizer, results: Value) -> Vec<RuntimeEvent> {
    answer(grok, results, "KillTask", "completed")
}

const RUN_TESTS: &str = "[subagent:general-purpose] run tests";

/// SUB_B's poll result, with these fields.
fn sub_b(fields: Value) -> Value {
    with(json!({ "task_id": SUB_B, "command": RUN_TESTS }), fields)
}

fn has_subagents(grok: &GrokNormalizer, turn_id: &str) -> Value {
    let outcome = GrokTurnOutcome { stop_reason: Some("end_turn".to_owned()), ..Default::default() };
    json::to_value(&grok.turn_completed(turn_id, &outcome, None))["payload"]["tokenUsage"]["hasSubagents"].clone()
}

/// The channel of `background_tasks`, `subagent_spawned` and `subagent_finished`.
const CHANNEL: &str = "_x.ai/session_notification";

/// One private update of the session `session_id`, on the live channel.
fn private_of(grok: &GrokNormalizer, session_id: &str, update: Value) -> Vec<RuntimeEvent> {
    grok.handle_xai_notification(CHANNEL, &json!({ "sessionId": session_id, "update": update }))
}
fn private(grok: &GrokNormalizer, update: Value) -> Vec<RuntimeEvent> {
    private_of(grok, SESSION, update)
}

/// A `background_tasks` listing one task.
fn snapshot(grok: &GrokNormalizer, task_id: &str, kind: &str, status: &str) -> Vec<RuntimeEvent> {
    listing(grok, json!([{ "task_id": task_id, "command": "c", "kind": kind, "status": status }]))
}
fn listing(grok: &GrokNormalizer, tasks: Value) -> Vec<RuntimeEvent> {
    private(grok, json!({ "sessionUpdate": "background_tasks", "tasks": tasks }))
}

fn backgrounded(grok: &GrokNormalizer, tool_call_id: &str, task_id: &str) -> Vec<RuntimeEvent> {
    let update = json!({ "sessionUpdate": "task_backgrounded", "tool_call_id": tool_call_id, "task_id": task_id, "command": "c" });
    grok.handle_xai_notification("_x.ai/task_backgrounded", &json!({ "sessionId": SESSION, "update": update }))
}

/// `subagent_spawned`, the captured shape (fixture 15): the child's session id IS its subagent id.
fn spawned(grok: &GrokNormalizer, subagent_id: &str, description: &str) -> Vec<RuntimeEvent> {
    private(
        grok,
        json!({
            "sessionUpdate": "subagent_spawned",
            "subagent_id": subagent_id,
            "parent_session_id": SESSION,
            "child_session_id": subagent_id,
            "subagent_type": "general-purpose",
            "description": description,
            "effective_context_source": "new",
            "model": "grok-4.7",
        }),
    )
}

/// `subagent_finished`, the captured shape: `output` when completed, `error` when cancelled (fixtures 15, 18).
fn finished(grok: &GrokNormalizer, subagent_id: &str, output: Option<&str>) -> Vec<RuntimeEvent> {
    let mut update = json!({ "sessionUpdate": "subagent_finished", "subagent_id": subagent_id, "child_session_id": subagent_id });
    let end = match output {
        Some(output) => json!({ "status": "completed", "output": output }),
        None => json!({ "status": "cancelled", "error": "Subagent was cancelled" }),
    };
    update = with(update, end);
    private(grok, with(update, json!({ "tool_calls": 1, "turns": 1, "duration_ms": 3731, "tokens_used": 12_011, "will_wake": false })))
}

/// `_x.ai/task_completed` for a killed shell, the captured shape (fixture 18).
fn shell_killed(grok: &GrokNormalizer, task_id: &str) -> Vec<RuntimeEvent> {
    let update = json!({
        "sessionUpdate": "task_completed",
        "task_snapshot": {
            "task_id": task_id,
            "command": "c",
            "output": "",
            "exit_code": null,
            "signal": "killed",
            "completed": true,
            "kind": "bash",
            "explicitly_killed": true,
            "kill_result_delivered": true,
            "owner_session_id": SESSION,
            "is_backgrounded": true,
        },
        "will_wake": false,
    });
    grok.handle_xai_notification("_x.ai/task_completed", &json!({ "sessionId": SESSION, "update": update }))
}

fn find_callers() -> Value {
    json!({ "prompt": "Find every caller of add() and report file:line.", "description": "find callers", "subagent_type": "explore" })
}

/// A foreground launch of "find callers", without its type.
fn plain_launch() -> Value {
    json!({ "prompt": "p", "description": "find callers" })
}

/// a failed spawn whose child ran settles its agent failed, with the reason
#[test]
fn a_failed_spawn_settles_its_agent_failed() {
    let grok = normalizer();
    started_by(&grok, "call-s1", json!({ "prompt": "p", "description": "nested", "subagent_type": "explore" }));
    spawned(&grok, SUB_A, "nested");
    let failed = ended_by(&grok, spawn_end("call-s1", "failed", "tool_execution_failed: the child crashed", None));
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["payload"]["status"], "failed");
    assert!(failed[0]["payload"]["summary"].as_str().unwrap().contains("the child crashed"));
}

/// a Stop that cuts a spawn no subagent_spawned joined ends its agent stopped: it never started
#[test]
fn a_stop_that_cuts_an_unjoined_spawn_ends_its_agent() {
    // Supervised, the CLI asks before it spawns (fixture 25): a Stop while that card is pending cuts the call, and no child exists to be cancelled:
    // no `subagent_finished` can come. Left live, the roster read it running and liveness held a deploy's drain for its hour.
    let grok = normalizer();
    started_by(&grok, "call-s1", plain_launch());
    let cut = grok.cut_turn_calls("Stopped.");
    let calls = table(&only(&cut, "item.completed"), &["itemId", "payload.detail"]);
    assert_eq!(calls, json!([["call-s1", "Stopped."]]), "the call is cut, as every cut call is");
    let ends = only(&cut, "task.completed");
    assert_eq!(statuses(&ends), json!([["task.completed", "call-s1", "stopped"]]));
    assert_eq!(ends[0]["payload"]["summary"], "Stopped before it started.");
    assert_eq!(stop(&grok), [], "nothing left live");
}

/// a spawn the CLI reports after the Stop cut it joins its launch: one agent, never a second
#[test]
fn a_spawn_reported_after_the_stop_joins_its_launch() {
    // Unsupervised, the CLI spawns at once and `subagent_spawned` follows in milliseconds: a Stop inside that window ends the launch "before it
    // started", and the late report must not start an agent of its own.
    let grok = normalizer();
    let mut rows = acp(&grok, spawn_start("call-s1", plain_launch()));
    rows.extend(grok.cut_turn_calls("Stopped."));
    rows.extend(spawned(&grok, SUB_A, "find callers"));
    rows.extend(finished(&grok, SUB_A, None));
    assert_eq!(statuses(&task_rows(&rows)), json!([["task.started", "call-s1", null], ["task.completed", "call-s1", "stopped"]]));
}

/// a foreground spawn its turn cut with no CLI end stays live until Stop
#[test]
fn a_foreground_spawn_with_no_cli_end_stays_live() {
    // An older CLI without `subagent_finished`, or one that never sends it: Stop, the session's stop or the exit ends the run.
    let grok = normalizer();
    started_by(&grok, "call-s1", plain_launch());
    spawned(&grok, SUB_A, "find callers");
    grok.end_turn();
    let late = acp(&grok, spawn_end("call-s1", "failed", "cancelled", None));
    assert_eq!(
        statuses(&task_rows(&late)),
        json!([["task.completed", "call-s1", "failed"]]),
        "a call that fails with its run still open fails the run it opened"
    );
    assert_eq!(stop(&grok), [], "…once");
}

/// the id a launch reports anywhere in its result is enough to resume it
#[test]
fn the_id_a_launch_reports_is_enough_to_resume_it() {
    let grok = normalizer();
    background_launched(&grok);
    // Still live as far as anything observable says: the resume's success is what proves the first run over, and its end settles the row.
    let started = started_by(&grok, "call-s2", json!({ "prompt": "Continue.", "resume_from": SUB_B }));
    assert_eq!(started["payload"]["taskId"], "call-bg");
    let end = ended_by(&grok, spawn_end("call-s2", "completed", "all green", completion(None)));
    assert_eq!(table(&end, &["payload.taskId", "payload.status", "payload.summary"]), json!([["call-bg", "completed", "all green"]]));
}

/// a resume the CLI refuses leaves the running agent running
#[test]
fn a_refused_resume_leaves_the_agent_running() {
    let grok = normalizer();
    background_launched(&grok);
    started_by(&grok, "call-s2", json!({ "prompt": "Continue.", "resume_from": SUB_B }));
    let refused = ended_by(&grok, spawn_end("call-s2", "failed", "The source subagent is still running.", None));
    assert!(refused.is_empty(), "the refusal ends the call, never the agent it named");
    assert_eq!(table(&task_rows(&stop(&grok)), &["payload.taskId"]), json!([["call-bg"]]), "still live, so still closed on Stop");
}

/// a resume of a running agent renames it only once the CLI took it
#[test]
fn a_resume_of_a_running_agent_renames_it_only_once_taken() {
    let request = json!({ "prompt": "Continue.", "description": "fix the flaky test", "subagent_type": "explore", "resume_from": SUB_B });
    let named = ["payload.title", "payload.role"];
    let refused = normalizer();
    background_launched(&refused);
    let started = started_by(&refused, "call-s2", request.clone());
    let start_names = ["payload.title", "payload.description", "payload.role"];
    assert_eq!(table(&[started], &start_names), json!([["run tests", "run tests", null]]));
    ended_by(&refused, spawn_end("call-s2", "failed", "The source subagent is still running.", None));
    assert_eq!(table(&task_rows(&stop(&refused)), &named), json!([["run tests", null]]), "it never received the request");

    let taken = normalizer();
    background_launched(&taken);
    started_by(&taken, "call-s2", request.clone());
    let end = ended_by(&taken, spawn_end("call-s2", "completed", "fixed", completion(None)));
    assert_eq!(table(&end, &named), json!([["fix the flaky test", "explore"]]));

    // The source ends between the call and its spawn: the run the spawn opens is the request's.
    let reopened = normalizer();
    background_launched(&reopened);
    started_by(&reopened, "call-s2", request);
    let mut rows = finished(&reopened, SUB_B, Some("sub-ok"));
    rows.extend(private(&reopened, json!({ "sessionUpdate": "subagent_spawned", "subagent_id": SUB_A, "resumed_from": SUB_B })));
    assert_eq!(
        table(&task_rows(&rows), &["type", "payload.title", "payload.role"]),
        json!([["task.completed", "run tests", null], ["task.started", "fix the flaky test", "explore"]])
    );
}

/// a resume that opens no run carries no prompt: the agent was never given it
#[test]
fn a_resume_that_opens_no_run_carries_no_prompt() {
    let grok = normalizer();
    let launched = started_by(&grok, "call-bg", json!({ "prompt": "Run the test suite.", "description": "run tests", "background": true }));
    assert_eq!(launched["payload"]["prompt"], "Run the test suite.", "the launch that opens the run carries its prompt");
    acp(&grok, spawn_end("call-bg", "completed", STARTED, text_answer(SUB_B, STARTED)));

    // Resumed while it still runs: the CLI refuses ("must be completed"), so no run opens, and a prompt on this start would head the running run in
    // the drill-in with words its agent never received.
    let refused = started_by(&grok, "call-s2", json!({ "prompt": "Continue, and also fix the flaky test.", "resume_from": SUB_B }));
    assert_eq!(refused["payload"]["taskId"], "call-bg");
    assert_eq!(refused["payload"].get("prompt"), None);
    ended_by(&grok, spawn_end("call-s2", "failed", "The source subagent is still running.", None));
}

/// a resume_from naming an id no launch reported starts a row of its own, under that id
#[test]
fn a_resume_from_of_an_unknown_id_starts_its_own_row() {
    let started = started_by(&normalizer(), "call-s9", json!({ "prompt": "Continue.", "resume_from": SUB_A }));
    assert_eq!(started["payload"]["taskId"], SUB_A);
    assert_eq!(started["payload"]["toolUseId"], "call-s9");
}

/// an id the launch itself named is never taken for its subagent's
#[test]
fn an_id_the_launch_named_is_never_its_subagents() {
    let grok = normalizer();
    // The prompt hands the new agent another agent's id; the result echoes it.
    started_by(&grok, "call-s1", json!({ "prompt": format!("Review what subagent {SUB_B} changed."), "description": "review" }));
    ended_by(&grok, spawn_end("call-s1", "completed", &format!("Reviewed {SUB_B}: fine."), completion(None)));
    let started = started_by(&grok, "call-s2", json!({ "prompt": "Continue.", "resume_from": SUB_B }));
    assert_eq!(started["payload"]["taskId"], SUB_B, "SUB_B was never call-s1's own id");
}

/// the CLI's own output names the subagent; a summary quoting other ids never steals them
#[test]
fn the_clis_own_output_names_the_subagent() {
    let grok = normalizer();
    // A live background shell of the parent's.
    backgrounded(&grok, "call-sh", SUB_B);
    started_by(&grok, "call-s1", json!({ "prompt": "Check the dev server.", "description": "check server" }));
    // The model's summary quotes the shell's id and the session's; the CLI's output names the subagent.
    ended_by(&grok, spawn_end("call-s1", "completed", &format!("Task {SUB_B} in {SESSION} serves :5173."), completion(Some(SUB_A))));
    let resumed = started_by(&grok, "call-s2", json!({ "prompt": "More.", "resume_from": SUB_A }));
    assert_eq!(resumed["payload"]["taskId"], "call-s1");
    // The shell stays a shell: its snapshot still ends IT.
    let ended = task_rows(&snapshot(&grok, SUB_B, "bash", "completed"));
    assert_eq!(table(&ended, &["type", "payload.taskId", "payload.taskType"]), json!([["task.completed", SUB_B, "shell"]]));
    let unknown = started_by(&grok, "call-s3", json!({ "prompt": "More.", "resume_from": SESSION }));
    assert_eq!(unknown["payload"]["taskId"], SESSION, "the session's own id was never taken for a subagent's");
}

/// hasSubagents: this turn launched one — a steer keeps it, a turn under a live one does not
#[test]
fn has_subagents_is_of_the_turn_that_launched_one() {
    let grok = normalizer();
    background_launched(&grok);
    grok.begin_turn(); // a steer re-opens the stream under the SAME turn id
    assert_eq!(has_subagents(&grok, "turn-1"), true);
    // The background agent is still live; turn 2 launched nothing (Codex's rule).
    assert_eq!(has_subagents(&grok, "turn-2"), false);
    // A background shell is not a subagent either.
    backgrounded(&grok, "call-sh", SUB_A);
    assert_eq!(has_subagents(&grok, "turn-3"), false);
}

// --- A background run's end: the poll and kill answers (T3's reader + the binary) ---

/// a poll answering running re-arms the agent; a finished one ends it with its output, once
#[test]
fn a_running_poll_re_arms_and_a_finished_one_ends_once() {
    let grok = normalizer();
    background_launched(&grok);
    let running = agent_rows(&poll(&grok, json!([sub_b(json!({ "status": "running", "output": "" }))])));
    assert_eq!(statuses(&running), json!([["task.progress", "call-bg", "running"]]), "no end: the row that keeps it live");
    assert_eq!(running[0]["payload"]["livenessTtlMs"], 3_600_000);

    let done = poll(&grok, json!([sub_b(json!({ "status": "completed", "output": "\n12 tests pass.\nNo failures." }))]));
    assert_eq!(
        table(&only(&done, "task.completed"), &["payload.taskId", "payload.status", "payload.summary", "payload.toolUseId"]),
        json!([["call-bg", "completed", "12 tests pass.\nNo failures.", "call-bg"]])
    );
    let again = poll(&grok, json!([sub_b(json!({ "status": "completed" }))]));
    assert!(agent_rows(&again).is_empty(), "a run already ended has no second end");
    assert_eq!(stop(&grok), [], "and nothing left live");
}

/// every status spelling and exit code T3's reader maps, in a MultiResult
#[test]
fn every_status_spelling_and_exit_code_in_a_multi_result() {
    let cases = [
        (json!({ "status": "success" }), Some("completed")),
        (json!({ "status": "succeeded" }), Some("completed")),
        (json!({ "status": "error" }), Some("failed")),
        (json!({ "status": "failed", "output": "boom" }), Some("failed")),
        (json!({ "status": "killed" }), Some("stopped")),
        (json!({ "status": "cancelled" }), Some("stopped")),
        (json!({ "status": "stopped" }), Some("stopped")),
        (json!({ "exit_code": 0 }), Some("completed")),
        (json!({ "exit_code": 3 }), Some("failed")),
        (json!({ "status": "pending" }), None),
        (json!({ "status": "mystery" }), None),
    ];
    for (fields, expected) in cases {
        let grok = normalizer();
        background_launched(&grok);
        let other = json!({ "task_id": "not-ours", "command": "sleep 9", "status": "completed" });
        let ended = only(&poll(&grok, json!([sub_b(fields.clone()), other])), "task.completed");
        let expected: Value = expected.into_iter().map(|status| json!([status])).collect();
        assert_eq!(table(&ended, &["payload.status"]), expected, "{fields}");
    }
}

/// the captured kill answer ends a run — outcome killed; snapshot fields on it end nothing
#[test]
fn the_captured_kill_answer_ends_a_run() {
    // Fixture 18: `{task_id, outcome: "killed", message}` for a subagent and a shell alike. `explicitly_killed` / `kill_result_delivered` are
    // `TaskSnapshot` fields of `_x.ai/task_completed`, never a kill answer's.
    let grok = normalizer();
    background_launched(&grok);
    backgrounded(&grok, "call-sh", SHELL);
    let snapshot_fields = json!([{ "task_id": SUB_B, "explicitly_killed": true, "kill_result_delivered": true }]);
    assert!(agent_rows(&kill(&grok, snapshot_fields)).is_empty());
    let refused = answer(&grok, json!([{ "task_id": SUB_B, "outcome": "killed" }]), "KillTask", "failed");
    assert!(agent_rows(&refused).is_empty(), "a failed kill call ends nothing");
    let kills = json!([
        { "task_id": SUB_B, "outcome": "killed", "message": "Subagent cancellation initiated" },
        { "task_id": SHELL, "outcome": "already_exited", "message": "Task had already completed" },
    ]);
    let expected = json!([["task.completed", "call-bg", "stopped"], ["task.completed", SHELL, "completed"]]);
    assert_eq!(statuses(&task_rows(&kill(&grok, kills.clone()))), expected);
    assert!(agent_rows(&kill(&grok, kills)).is_empty(), "never a second end");
}

/// an already_exited kill outcome ends a run it finds live as completed, or by the answer's own status
#[test]
fn an_already_exited_kill_ends_a_live_run() {
    // Captured (fixture 27): `{task_id, outcome: "already_exited", message}` ("Task had already completed", "Subagent already completed"), no
    // status, no exit code. Nobody stopped the task: the kill found it done. The CLI had reported that end first in the capture; this is the reading
    // for a run whose end the adapter never saw.
    let cases = [
        (json!({ "outcome": "already_exited", "message": "Subagent already completed" }), "completed"),
        (json!({ "outcome": "already_exited", "status": "running" }), "completed"),
        (json!({ "outcome": "already_exited", "status": "completed" }), "completed"),
        (json!({ "outcome": "already_exited", "status": "failed" }), "failed"),
        (json!({ "outcome": "already_exited", "exit_code": 0 }), "completed"),
        (json!({ "outcome": "already_exited", "exit_code": 1 }), "failed"),
        (json!({ "outcome": "killed", "status": "completed" }), "stopped"),
    ];
    for (fields, expected) in cases {
        let grok = normalizer();
        background_launched(&grok);
        let ended = only(&kill(&grok, json!([with(json!({ "task_id": SUB_B }), fields.clone())])), "task.completed");
        assert_eq!(table(&ended, &["payload.status"]), json!([[expected]]), "{fields}");
    }
}

/// an answer arriving between turns ends the agent on the turn it ran in
#[test]
fn an_answer_between_turns_ends_the_agent_on_its_turn() {
    let turn = turn_cursor(Some("turn-1"));
    let grok = normalizer_on(&turn);
    background_launched(&grok);
    grok.end_turn();
    turn.take(); // the CLI woke the parent on its own: no turn of ours
    let answered = poll(&grok, json!([sub_b(json!({ "status": "completed", "output": "ok" }))]));
    assert_eq!(table(&only(&answered, "task.completed"), &["turnId"]), json!([["turn-1"]]));
}

/// a poll ends a known shell with its first output line; an id nobody reported starts nothing
#[test]
fn a_poll_ends_a_known_shell_and_starts_nothing_unknown() {
    let grok = normalizer();
    backgrounded(&grok, "call-sh", SUB_A);
    let dev = |fields: Value| json!([with(json!({ "task_id": SUB_A, "command": "npm run dev" }), fields)]);
    let running = agent_rows(&poll(&grok, dev(json!({ "status": "running", "output": "ready on :5173" }))));
    assert_eq!(table(&running, &["type", "payload.taskId", "payload.agentKind"]), json!([["task.progress", SUB_A, "background"]]));
    let unknown = json!([
        { "task_id": "0000aaaa-0000-7000-8000-000000000001", "command": "[subagent:explore] old work", "status": "completed" },
        { "task_id": "0000aaaa-0000-7000-8000-000000000002", "command": "sleep 9", "status": "completed" },
    ]);
    assert!(agent_rows(&poll(&grok, unknown)).is_empty(), "no row for work this session never named");
    let done = only(&poll(&grok, dev(json!({ "exit_code": 1, "output": "\nError: port in use\nat x" }))), "task.completed");
    assert_eq!(table(&done, &["payload.taskId", "payload.status", "payload.summary"]), json!([[SUB_A, "failed", "Error: port in use"]]));
    assert_eq!(stop(&grok), [], "the shell is gone");
}

// --- A task whose end the CLI reported never starts again; one the adapter closed itself, shell or subagent, counts live again on any CLI report
// that it still runs (a listing, a start frame, a poll) ---

type Report = fn(&GrokNormalizer) -> Vec<RuntimeEvent>;

/// A snapshot listing SHELL alone, with this status.
fn list_shell(grok: &GrokNormalizer, status: &str) -> Vec<RuntimeEvent> {
    snapshot(grok, SHELL, "bash", status)
}

/// SHELL's poll, with these fields.
fn poll_shell(grok: &GrokNormalizer, fields: Value) -> Vec<RuntimeEvent> {
    poll(grok, json!([with(json!({ "task_id": SHELL, "command": "c" }), fields)]))
}

/// The late start frames: `_x.ai/task_backgrounded`, and the `BackgroundTaskStarted` discriminant.
fn late_starts(grok: &GrokNormalizer) -> Vec<RuntimeEvent> {
    let mut events = backgrounded(grok, "call-late", SHELL);
    events.extend(acp(
        grok,
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call-late-2",
            "status": "completed",
            "rawOutput": { "type": "BackgroundTaskStarted", "task_id": SHELL, "command": "c" },
        }),
    ));
    events
}

/// a shell whose end the CLI reported never starts again — by a snapshot or a late frame
#[test]
fn a_shell_the_cli_ended_never_starts_again() {
    let ends: [(&str, &str, Report); 4] = [
        ("its snapshot status", "completed", |grok| list_shell(grok, "completed")),
        ("a poll", "failed", |grok| poll_shell(grok, json!({ "exit_code": 1 }))),
        ("a kill", "stopped", |grok| kill(grok, json!([{ "task_id": SHELL, "outcome": "killed" }]))),
        ("task_completed", "stopped", |grok| shell_killed(grok, SHELL)),
    ];
    for (how, status, end) in ends {
        let grok = normalizer();
        list_shell(&grok, "running");
        assert_eq!(statuses(&task_rows(&end(&grok))), json!([["task.completed", SHELL, status]]), "{how}");
        for listed in ["running", "completed"] {
            assert!(agent_rows(&list_shell(&grok, listed)).is_empty(), "{how}, then listed {listed}");
        }
        assert!(agent_rows(&late_starts(&grok)).is_empty(), "{how}, then a late start frame");
        assert!(agent_rows(&listing(&grok, json!([]))).is_empty(), "{how}");
        assert_eq!(stop(&grok), [], "{how}: nothing is live");
    }
}

/// a shell the adapter closed itself counts live again while the CLI still lists it running
#[test]
fn a_shell_the_adapter_closed_counts_live_again() {
    // Stop, the session's stop and the exit write the end themselves, and so does a task dropping out of a snapshot unannounced: none is the CLI's
    // word that the shell stopped (whether `session/cancel` kills it is not captured), and a deploy must never kill running work.
    let ends: [(&str, &str, Report); 2] = [("Stop", "stopped", stop), ("dropping out", "completed", |grok| listing(grok, json!([])))];
    let restarted = json!([["task.started", SHELL, null]]);
    for (how, status, end) in ends {
        let grok = normalizer();
        list_shell(&grok, "running");
        assert_eq!(statuses(&task_rows(&end(&grok))), json!([["task.completed", SHELL, status]]), "{how}");
        assert_eq!(statuses(&agent_rows(&list_shell(&grok, "running"))), restarted, "{how}, listed");
        let stopped: Vec<Value> = stop(&grok).iter().map(json::to_value).collect();
        assert_eq!(statuses(&stopped), json!([["task.completed", SHELL, "stopped"]]), "{how}: live again, so Stop closes it again");
    }
    let grok = normalizer();
    list_shell(&grok, "running");
    stop(&grok);
    assert_eq!(statuses(&agent_rows(&backgrounded(&grok, "call-late", SHELL))), restarted, "a late start frame");
}

/// a terminal listing of a shell the adapter closed is the CLI's end: no row, and final
#[test]
fn a_terminal_listing_of_a_closed_shell_is_final() {
    let grok = normalizer();
    list_shell(&grok, "running");
    stop(&grok);
    assert!(agent_rows(&list_shell(&grok, "completed")).is_empty(), "the end is already written");
    assert!(agent_rows(&list_shell(&grok, "running")).is_empty(), "and now it is the CLI's word");
    assert!(agent_rows(&late_starts(&grok)).is_empty());
    assert_eq!(stop(&grok), [], "nothing is live");
}

/// a shell Stop closed counts live again when a poll answers running — its own start row
#[test]
fn a_shell_stop_closed_counts_live_on_a_running_poll() {
    let grok = normalizer();
    backgrounded(&grok, "call-sh", SHELL);
    assert_eq!(statuses(&task_rows(&stop(&grok))), json!([["task.completed", SHELL, "stopped"]]));
    let running = || agent_rows(&poll_shell(&grok, json!({ "status": "running" })));
    let revived = running();
    assert_eq!(statuses(&revived), json!([["task.started", SHELL, null]]));
    assert_eq!(revived[0]["payload"]["toolUseId"], "call-sh", "its own start, re-emitted: a late delivery");
    assert_eq!(statuses(&running()), json!([["task.progress", SHELL, null]]), "re-armed, with no status");
    assert_eq!(
        statuses(&agent_rows(&list_shell(&grok, "pending"))),
        json!([["task.progress", SHELL, null]]),
        "a status change says no status either: it would reopen the roster's row"
    );
    let done = poll_shell(&grok, json!({ "status": "completed", "output": "bye" }));
    assert_eq!(statuses(&task_rows(&done)), json!([["task.completed", SHELL, "completed"]]));
    assert!(running().is_empty(), "the CLI's end is final");
    assert!(agent_rows(&list_shell(&grok, "running")).is_empty());
}

/// a subagent Stop closed counts live again on any CLI report that it still runs
#[test]
fn a_subagent_stop_closed_counts_live_on_any_report() {
    let poll_running: Report = |grok| poll(grok, json!([sub_b(json!({ "status": "running" }))]));
    let reports: [(&str, Report); 3] = [
        ("a poll answering running", poll_running),
        ("a snapshot listing it", |grok| snapshot(grok, SUB_B, "subagent", "running")),
        ("a start frame naming its launch", |grok| backgrounded(grok, "call-bg", SUB_B)),
    ];
    for (how, report) in reports {
        let grok = normalizer();
        background_launched(&grok);
        assert_eq!(statuses(&task_rows(&stop(&grok))), json!([["task.completed", "call-bg", "stopped"]]), "{how}");
        let revived = agent_rows(&report(&grok));
        assert_eq!(statuses(&revived), json!([["task.started", "call-bg", null]]), "{how}");
        assert_eq!(revived[0]["payload"]["toolUseId"], "call-bg", "{how}: its own launch — a late delivery");
        assert_eq!(revived[0]["payload"]["livenessTtlMs"], 3_600_000, "{how}: its hour");
        assert_eq!(
            statuses(&agent_rows(&poll_running(&grok))),
            json!([["task.progress", "call-bg", null]]),
            "{how}: re-armed, with no status that would reopen the roster's row"
        );
        let done = poll(&grok, json!([sub_b(json!({ "status": "completed", "output": "ok" }))]));
        assert_eq!(statuses(&task_rows(&done)), json!([["task.completed", "call-bg", "completed"]]), "{how}");
        assert!(agent_rows(&poll_running(&grok)).is_empty(), "{how}: the CLI's end is final");
    }
}

/// the CLI's end of a task Stop closed writes no second end, and is final
#[test]
fn the_clis_end_of_a_stopped_task_is_final() {
    let grok = normalizer();
    backgrounded(&grok, "call-sh", SHELL);
    background_launched(&grok);
    stop(&grok);
    let ends = json!([{ "task_id": SHELL, "command": "c", "status": "completed", "output": "bye" }, sub_b(json!({ "status": "completed", "output": "ok" }))]);
    assert!(agent_rows(&poll(&grok, ends)).is_empty(), "the adapter already wrote both ends");
    let running = json!([{ "task_id": SHELL, "command": "c", "status": "running" }, sub_b(json!({ "status": "running" }))]);
    assert!(agent_rows(&poll(&grok, running)).is_empty(), "and the CLI's word is final");
    assert!(agent_rows(&list_shell(&grok, "running")).is_empty());
}

/// a resting listing of a task Stop closed says nothing — neither a run nor an end
#[test]
fn a_resting_listing_of_a_stopped_task_says_nothing() {
    let grok = normalizer();
    list_shell(&grok, "running");
    background_launched(&grok);
    stop(&grok);
    assert!(agent_rows(&list_shell(&grok, "paused")).is_empty(), "a resting shell");
    assert!(agent_rows(&snapshot(&grok, SUB_B, "subagent", "idle")).is_empty(), "a resting subagent");
    assert_eq!(only(&list_shell(&grok, "running"), "task.started").len(), 1, "a later run still counts");
}

/// an ended subagent's ids outlive its launch's memory: a snapshot listing one is no new shell
#[test]
fn an_ended_subagents_ids_outlive_its_launch() {
    let grok = normalizer();
    background_launched(&grok);
    let done = poll(&grok, json!([sub_b(json!({ "status": "completed", "output": "ok" }))]));
    assert_eq!(only(&done, "task.completed").len(), 1);
    // As many later launches push SUB_B's id out of the launch memory.
    for index in 0..2_000 {
        let call_id = format!("call-many-{index}");
        let id = format!("01a0c1ab-0000-7000-8000-{index:012}");
        acp(&grok, spawn_start(&call_id, json!({ "prompt": "p", "background": true })));
        acp(&grok, spawn_end(&call_id, "completed", STARTED, text_answer(&id, STARTED)));
    }
    assert!(agent_rows(&snapshot(&grok, SUB_B, "subagent", "completed")).is_empty());
}

/// an ended shell's id quoted in a subagent's answer is never taken for the agent's
#[test]
fn an_ended_shells_quoted_id_is_never_the_agents() {
    let grok = normalizer();
    backgrounded(&grok, "call-sh", SHELL);
    poll(&grok, json!([{ "task_id": SHELL, "command": "npm run dev", "status": "completed", "output": "bye" }]));
    acp(&grok, spawn_start("call-bg", background_input()));
    let lead = format!("Subagent started; it reads the log {SHELL} left.");
    acp(&grok, spawn_end("call-bg", "completed", &lead, text_answer(SUB_B, &lead)));
    assert!(agent_rows(&list_shell(&grok, "completed")).is_empty(), "the shell's listing is not the agent's end");
    assert_eq!(statuses(&task_rows(&stop(&grok))), json!([["task.completed", "call-bg", "stopped"]]), "the agent was still running");
}

/// a resume clears `listed`: a snapshot without the resumed agent does not end it mid-resume
#[test]
fn a_resume_clears_listed() {
    let grok = normalizer();
    background_launched(&grok);
    snapshot(&grok, SUB_B, "subagent", "running");
    started_by(&grok, "call-s2", json!({ "prompt": "Continue.", "resume_from": SUB_B }));
    assert!(agent_rows(&listing(&grok, json!([]))).is_empty(), "the resumed run is not the listed one");
    let end = ended_by(&grok, spawn_end("call-s2", "completed", "resumed and done", completion(None)));
    assert_eq!(
        table(&end, &["payload.taskId", "payload.status", "payload.summary"]),
        json!([["call-bg", "completed", "resumed and done"]]),
        "the resume's own end lands"
    );
}

/// only grok_build's spawn_subagent launches a subagent; `background` is its background flag
#[test]
fn only_grok_builds_spawn_subagent_launches() {
    let grok = normalizer();
    let mut elsewhere = spawn_start("call-mcp", json!({ "prompt": "p" }));
    elsewhere["_meta"]["x.ai/tool"]["namespace"] = "mcp".into();
    let elsewhere = acp(&grok, elsewhere);
    assert!(agent_rows(&elsewhere).is_empty(), "another namespace's tool of that name is not the CLI's");
    assert_eq!(only(&elsewhere, "item.started")[0]["payload"]["itemType"], "dynamic_tool_call");
    let bare = json!({ "sessionUpdate": "tool_call", "toolCallId": "call-b", "title": "spawn_subagent", "rawInput": { "prompt": "p" } });
    assert!(agent_rows(&acp(&grok, bare)).is_empty(), "no vendor block: no namespace to trust");
    let started = started_by(&grok, "call-s1", json!({ "prompt": "p", "description": "d", "is_background": true }));
    assert_eq!(started["payload"]["isBackgrounded"], false, "`is_background` is run_terminal_command's spelling");
}

// --- One bubble per prompt: a steer's reply, and a CLI prompt's held frames that join our open turn ---

/// One `agent_message_chunk`, naming the prompt that produced it when `prompt_id` is given.
fn chunk_of(grok: &GrokNormalizer, text: &str, prompt_id: Option<&str>) -> Vec<RuntimeEvent> {
    let meta = prompt_id.map_or_else(|| json!({}), |id| json!({ "promptId": id }));
    grok.handle_session_update(&json!({ "sessionId": SESSION, "update": text_chunk(text), "_meta": meta }))
}

/// Each assistant bubble's text, in the order the bubbles opened.
fn bubble_texts(events: &[RuntimeEvent]) -> Vec<String> {
    let mut bubbles = indexmap::IndexMap::<Value, String>::new();
    for event in only(events, "content.delta") {
        if event["payload"]["streamKind"] == "assistant_text" {
            bubbles.entry(event["itemId"].clone()).or_default().push_str(event["payload"]["delta"].as_str().unwrap());
        }
    }
    bubbles.into_values().collect()
}

/// `item.started` / `item.completed` of the assistant bubbles and the item each names, in order.
fn bubble_edges(events: &[RuntimeEvent]) -> Vec<(String, String)> {
    let mut rows: Vec<Value> = events.iter().map(json::to_value).collect();
    rows.retain(|row| (row["type"] == "item.started" || row["type"] == "item.completed") && row["payload"]["itemType"] == "assistant_message");
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    rows.iter().map(|row| (text(&row["type"]), text(&row["itemId"]))).collect()
}

/// one bubble per prompt: a chunk naming another prompt closes the open bubble and opens its own
#[test]
fn one_bubble_per_prompt() {
    // Our prompt P streams; the CLI's own prompt W's held frames join our open turn (past the hold, or a card on our turn: `prompt_queue.rs`); P
    // goes on. ACP's chunks name no message, but every one names its prompt (`_meta.promptId`, fixtures README 19): three bubbles, never one.
    let grok = normalizer();
    let chunks = [("p1 ", "P"), ("p2 ", "P"), ("w1 ", "W"), ("w2 ", "W"), ("p3", "P")];
    let events: Vec<RuntimeEvent> = chunks.into_iter().flat_map(|(text, prompt)| chunk_of(&grok, text, Some(prompt))).collect();
    assert_eq!(bubble_texts(&events), ["p1 p2 ", "w1 w2 ", "p3"]);
    let edges = bubble_edges(&events);
    let kinds: Vec<&str> = edges.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(
        kinds,
        ["item.started", "item.completed", "item.started", "item.completed", "item.started"],
        "three opened, the first two closed as the next prompt's first chunk arrives"
    );
    assert_eq!(edges[1].1, edges[0].1, "each closes before the next opens");
    assert!(events.iter().all(|event| event.turn_id.as_deref() == Some("turn-1")), "all on the one open turn");
    // Whitespace never opens a bubble, even under a prompt of its own.
    assert!(bubble_texts(&chunk_of(&grok, "  ", Some("W"))).is_empty(), "a blank chunk of another prompt opens nothing");
}

/// a prompt's dispatch keeps a prompt-named bubble open for its late chunks, and closes one no chunk named
#[test]
fn a_dispatch_keeps_a_named_bubble_and_closes_an_unnamed_one() {
    // A steer: the cancelled prompt's bubble stays open at the steered prompt's dispatch, so a chunk it flushes after the cancel still joins it; the
    // steered prompt's first chunk closes it.
    let named = normalizer();
    let mut events = chunk_of(&named, "one;", Some("P1"));
    assert_eq!(named.begin_turn(), [], "a named bubble stays open at the dispatch");
    events.extend(chunk_of(&named, " two", Some("P1")));
    events.extend(chunk_of(&named, "stop", Some("P2")));
    assert_eq!(bubble_texts(&events), ["one; two", "stop"]);
    // With no prompt id to compare, the bubble closes at the dispatch (T3's rule, `AcpSessionRuntime.ts:1033-1034`), so the next prompt's text is a
    // bubble of its own.
    let unnamed = normalizer();
    let mut events = chunk_of(&unnamed, "one;", None);
    let opened = bubble_edges(&events);
    assert_eq!(opened.len(), 1);
    let closed = vec![("item.completed".to_owned(), opened[0].1.clone())];
    assert_eq!(bubble_edges(&unnamed.begin_turn()), closed, "the dispatch closes the unnamed bubble");
    events.extend(chunk_of(&unnamed, "two", None));
    assert_eq!(bubble_texts(&events), ["one;", "two"]);
}

// --- A subagent's child session (fixture 15: its frames arrive under its own id) ---

/// A frame of the child session `child_id`, in the captured `session/update` shape.
fn child_frame(grok: &GrokNormalizer, child_id: &str, update: Value) -> Vec<RuntimeEvent> {
    grok.handle_session_update(&json!({ "sessionId": child_id, "update": update, "_meta": { "promptId": "child-prompt" } }))
}

/// A foreground launch whose `subagent_spawned` has named its child session SUB_A.
fn with_child() -> GrokNormalizer {
    let grok = normalizer();
    started_by(&grok, "call-s1", find_callers());
    spawned(&grok, SUB_A, "find callers");
    grok
}

/// a child's turn_completed is never the parent turn's usage
#[test]
fn a_childs_turn_completed_is_never_the_parents_usage() {
    let grok = with_child();
    let usage = json!({ "inputTokens": 23_451, "outputTokens": 95, "totalTokens": 23_546, "costUsdTicks": 146_390_400 });
    let end = json!({ "sessionUpdate": "turn_completed", "prompt_id": "child-prompt", "stop_reason": "end_turn", "usage": usage });
    private_of(&grok, SUB_A, end);
    private_of(&grok, SUB_A, json!({ "sessionUpdate": "response_completed", "usage": { "input_tokens": 10_078, "output_tokens": 58 } }));
    assert_eq!(grok.turn_usage(), None, "the parent's turn has reported no usage of its own");
}

/// a child's catalog, title, mode, model and context size never become the parent's
#[test]
fn a_childs_session_state_never_becomes_the_parents() {
    let grok = with_child();
    let commands = |name: &str| json!({ "sessionUpdate": "available_commands_update", "availableCommands": [{ "name": name, "description": "c" }] });
    acp(&grok, commands("compact"));
    let mut events = child_frame(&grok, SUB_A, commands("only-the-childs"));
    events.extend(child_frame(&grok, SUB_A, json!({ "sessionUpdate": "session_info_update", "title": "Child's title" })));
    events.extend(child_frame(&grok, SUB_A, json!({ "sessionUpdate": "current_mode_update", "currentModeId": "plan" })));
    events.extend(private_of(&grok, SUB_A, json!({ "sessionUpdate": "model_changed", "model_id": "grok-4.5" })));
    events.extend(grok.handle_session_update(&json!({
        "sessionId": SUB_A,
        "update": { "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "hm" } },
        "_meta": { "promptId": "child-prompt", "totalTokens": 11_549 },
    })));
    assert_eq!(grok.slash_commands().iter().map(|command| command.name.as_str()).collect::<Vec<_>>(), ["compact"]);
    assert!(only(&events, "thread.metadata.updated").is_empty(), "the child's title is not the thread's");
    assert!(!grok.is_plan_mode_active());
    assert_eq!(grok.context_size(), None, "the child's context size is not the thread's");
    assert!(only(&events, "thread.token-usage.updated").is_empty());
}

/// a child's hooks, permission_denied and self-resolved interactions are not the parent's
#[test]
fn a_childs_hooks_and_interactions_are_not_the_parents() {
    let grok = with_child();
    let hook = json!({ "sessionUpdate": "hook_run_started", "event_name": "permission_denied", "tool_name": "write", "count": 1 });
    let mut events = private_of(&grok, SUB_A, hook);
    events.extend(private_of(&grok, SUB_A, json!({ "sessionUpdate": "pending_interaction", "tool_call_id": "call-c", "kind": "permission" })));
    events.extend(private_of(&grok, SUB_A, json!({ "sessionUpdate": "interaction_resolved", "tool_call_id": "call-c" })));
    assert_eq!(events, [], "a hook row names no owner: a child's would land in the parent timeline");
    assert!(!grok.saw_permission_denied());
    assert!(!grok.approvals_were_self_resolved());
}

/// only a call the CLI asks about under support_permission says, resolved unasked, that approvals are off
#[test]
fn only_a_gated_call_resolved_unasked_says_approvals_are_off() {
    let self_resolved = |file: &str| {
        let grok = normalizer();
        for frame in agent_frames(&read_capture(file)) {
            let params = frame.params.unwrap_or_default();
            match frame.method.as_deref() {
                Some("session/update") => drop(grok.handle_session_update(&params)),
                Some(method @ "_x.ai/session_notification") => drop(grok.handle_xai_notification(method, &params)),
                _ => {}
            }
        }
        grok.approvals_were_self_resolved()
    };
    assert!(!self_resolved("03b-bash-output-accumulation.ndjson"), "a shell command never asks");
    assert!(!self_resolved("31-question-cancelled.ndjson"), "a question resolves two interactions, asking for none");
    assert!(self_resolved("09b-permission-mode-auto.ndjson"), "a write asks wherever the setting reaches the CLI");
}

/// a child's words open its agent's own segment; its turn end closes it and leaves the parent's open
#[test]
fn a_childs_words_open_its_agents_own_segment() {
    let grok = with_child();
    let parent = acp(&grok, text_chunk("Waiting."));
    let words: Vec<Value> = child_frame(&grok, SUB_A, text_chunk("sub-ok")).iter().map(json::to_value).collect();
    assert_eq!(table(&words[..2], &["type", "agentId"]), json!([["item.started", "call-s1"], ["content.delta", "call-s1"]]));
    let delta = &words[1];
    assert_eq!(delta["turnId"], "turn-1");
    assert!(delta["itemId"].is_string());
    assert_ne!(delta["itemId"], only(&parent, "content.delta")[0]["itemId"], "never the parent's bubble");
    let end = json!({ "sessionUpdate": "turn_completed", "prompt_id": "child-prompt", "stop_reason": "end_turn" });
    let ended: Vec<Value> = private_of(&grok, SUB_A, end).iter().map(json::to_value).collect();
    assert_eq!(table(&ended, &["type", "itemId", "agentId"]), json!([["item.completed", delta["itemId"], "call-s1"]]));
    let more = acp(&grok, text_chunk(" Done."));
    assert!(only(&more, "item.started").is_empty(), "the parent's bubble is still the open one");
}

/// a background agent's words after the parent's turn ended are turnless, closed by their own completion
#[test]
fn a_background_agents_words_after_the_turn_are_turnless() {
    let turn = turn_cursor(Some("turn-1"));
    let grok = normalizer_on(&turn);
    started_by(&grok, "call-bg", background_input());
    spawned(&grok, SUB_B, "run tests");
    grok.end_turn();
    turn.take();
    let words = child_frame(&grok, SUB_B, text_chunk("bg-done"));
    let thought = child_frame(&grok, SUB_B, json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "ok" } }));
    for event in words.iter().chain(&thought).map(json::to_value) {
        assert_eq!(event.get("turnId"), None, "{} rides no turn", event["type"]);
        assert_eq!(event["agentId"], "call-bg");
        assert!(event["itemId"].is_string(), "{} names its item", event["type"]);
    }
    let rows: Vec<Value> = finished(&grok, SUB_B, Some("bg-done")).iter().map(json::to_value).collect();
    let item = |events: &[RuntimeEvent]| only(events, "content.delta")[0]["itemId"].clone();
    assert_eq!(
        table(&rows, &["type", "itemId", "payload.taskId"]),
        json!([["item.completed", item(&thought), null], ["item.completed", item(&words), null], ["task.completed", null, "call-bg"]]),
        "the run's end closes its open thinking and words before its task row"
    );
}

/// a run's end closes its child's open calls BEFORE its task row
#[test]
fn a_runs_end_closes_its_childs_open_calls_first() {
    let grok = with_child();
    let call = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call-child-1",
        "title": "run_terminal_command",
        "rawInput": { "command": "sleep 302" },
    });
    assert_eq!(only(&child_frame(&grok, SUB_A, call), "item.started")[0]["agentId"], "call-s1");
    let ended = finished(&grok, SUB_A, None);
    let rows: Vec<Value> = ended.iter().map(json::to_value).collect();
    let expected = json!([["item.completed", "call-child-1", null], ["task.completed", null, "call-s1"]]);
    assert_eq!(table(&rows, &["type", "itemId", "payload.taskId"]), expected);
    assert_eq!(rows[0]["payload"]["status"], "failed");
    assert_eq!(rows[0]["agentId"], "call-s1");
    assert_eq!(rows[0]["turnId"], "turn-1", "on the turn the call started in");
}

// --- background_tasks: a row only when something the roster reads changed ---

/// The dev server's listing entry, with these fields.
fn dev(fields: Value) -> Value {
    let entry = json!({
        "task_id": SHELL, "command": "npm run dev", "description": "dev server", "kind": "bash", "output_file": "~/out.log", "status": "running",
    });
    with(entry, fields)
}
fn dev_running() -> Value {
    dev(json!({}))
}

/// an unchanged background_tasks listing emits nothing, however often it is restated
#[test]
fn an_unchanged_listing_emits_nothing() {
    let grok = normalizer();
    let other = "01a0c1a7-4444-7fc3-894b-56f0bb60a6db";
    assert_eq!(table(&agent_rows(&listing(&grok, json!([dev_running()]))), &["type"]), json!([["task.started"]]));
    for _ in 0..3 {
        assert_eq!(listing(&grok, json!([dev_running()])), []);
    }
    // Another task starting restates this one: still nothing for it.
    let second = listing(&grok, json!([dev_running(), { "task_id": other, "command": "sleep 9", "kind": "bash", "status": "running" }]));
    assert_eq!(table(&agent_rows(&second), &["type", "payload.taskId"]), json!([["task.started", other]]));
}

/// a changed listing emits exactly one row, carrying every change
#[test]
fn a_changed_listing_emits_exactly_one_row() {
    let grok = normalizer();
    listing(&grok, json!([dev_running()]));
    let renamed = agent_rows(&listing(&grok, json!([dev(json!({ "description": "vite" }))])));
    assert_eq!(
        table(&renamed, &["type", "payload.title", "payload.status"]),
        json!([["task.updated", "vite", null]]),
        "a new title is one status-less update"
    );
    let changed = json!([dev(json!({ "description": "vite 2", "status": "waiting", "output_file": "~/b.log" }))]);
    assert_eq!(
        table(&agent_rows(&listing(&grok, changed.clone())), &["type", "payload.title", "payload.status", "payload.outputFile"]),
        json!([["task.updated", "vite 2", "waiting", "~/b.log"]]),
        "status, title and output file: one row"
    );
    assert_eq!(listing(&grok, changed), []);
}

/// a listing's cancelled status ends the task once — Stop then writes no second end
#[test]
fn a_cancelled_listing_ends_the_task_once() {
    let grok = normalizer();
    listing(&grok, json!([dev_running()]));
    let ended = agent_rows(&listing(&grok, json!([dev(json!({ "status": "cancelled" }))])));
    assert_eq!(statuses(&ended), json!([["task.completed", SHELL, "stopped"]]));
    assert_eq!(stop(&grok), []);
}

/// a task first listed already finished is never started
#[test]
fn a_task_first_listed_finished_is_never_started() {
    for status in ["completed", "failed", "cancelled"] {
        let grok = normalizer();
        assert_eq!(listing(&grok, json!([dev(json!({ "status": status }))])), [], "{status}");
        assert_eq!(grok.background_task_run(SHELL), BackgroundTaskRun::Ended, "{status}");
    }
}

/// an odd field of a listed task costs that field, never the listing
#[test]
fn an_odd_field_of_a_listed_task_costs_that_field() {
    let grok = normalizer();
    let odd = json!({ "task_id": SHELL, "command": "sleep 9", "status": 1, "kind": 2, "description": 3, "output_file": 4 });
    assert_eq!(
        table(&agent_rows(&listing(&grok, json!([null, odd]))), &["type", "payload.taskId", "payload.taskType", "payload.title", "payload.outputFile"]),
        json!([["task.started", SHELL, "shell", "sleep 9", null]])
    );
}

/// a revived shell's changes ride a status-less row; an unchanged listing still says nothing
#[test]
fn a_revived_shells_changes_ride_a_status_less_row() {
    let grok = normalizer();
    listing(&grok, json!([dev_running()]));
    stop(&grok);
    assert_eq!(table(&agent_rows(&listing(&grok, json!([dev_running()]))), &["type"]), json!([["task.started"]]));
    assert_eq!(listing(&grok, json!([dev_running()])), []);
    let waiting = agent_rows(&listing(&grok, json!([dev(json!({ "status": "waiting" }))])));
    assert_eq!(
        table(&waiting, &["type", "payload.status"]),
        json!([["task.progress", null]]),
        "never a status that would reopen the roster's row"
    );
}

/// a child session's listing never ends the parent's tasks
#[test]
fn a_childs_listing_never_ends_the_parents_tasks() {
    let grok = with_child();
    listing(&grok, json!([dev_running()]));
    let child_shell = "call-88e87ad3-152e-4eab-b522-89fc544e8db5-0";
    let task = json!({ "task_id": child_shell, "command": "sleep 20", "kind": "bash", "status": "running" });
    let child = private_of(&grok, SUB_A, json!({ "sessionUpdate": "background_tasks", "tasks": [task] }));
    assert_eq!(
        table(&agent_rows(&child), &["type", "payload.taskId", "payload.agentId"]),
        json!([["task.started", child_shell, "call-s1"]]),
        "the child's shell is its agent's; the parent's dev server did not drop out"
    );
    assert_eq!(listing(&grok, json!([dev_running()])), [], "…and the parent's listing never ends the child's shell");
}

// --- Loops (fixture 29): the teardown and a second run. A goal (fixture 30) is the thread's goal, not a roster row: `goal_test.rs`. ---

const LOOP_ID: &str = "01a0de9b-e17c-7fa0-83dc-a436461e59b5";

/// One scheduler report, shaped as fixture 29 records it.
fn scheduler(grok: &GrokNormalizer, session_update: &str, extra: Value) -> Vec<RuntimeEvent> {
    let update = json!({
        "sessionUpdate": session_update,
        "task_id": LOOP_ID,
        "prompt": "Reply with exactly: tick\n\nOne fire does only this.",
        "human_schedule": "every 1 minute",
        "next_fire_at": "2026-09-26T16:45:52.892176827+00:00",
    });
    grok.handle_xai_notification(&format!("_x.ai/{session_update}"), &json!({ "sessionId": SESSION, "update": with(update, extra) }))
}
fn loop_created(grok: &GrokNormalizer) -> Vec<RuntimeEvent> {
    scheduler(grok, "scheduled_task_created", json!({}))
}
/// A loop's fire, as `[type, id, status]`.
fn loop_fired(grok: &GrokNormalizer) -> Value {
    statuses(&scheduler(grok, "scheduled_task_fired", json!({ "subagent_id": "sub-1" })).iter().map(json::to_value).collect::<Vec<_>>())
}

/// the session's end closes a live loop; a later fire notes itself, the CLI re-creating it is a new run
#[test]
fn the_sessions_end_closes_a_live_loop() {
    let grok = normalizer();
    let first: Vec<Value> = loop_created(&grok).iter().map(json::to_value).collect();
    assert_eq!(statuses(&first), json!([["task.started", LOOP_ID, null]]));

    let closed = only(&stop(&grok), "task.completed");
    assert_eq!(table(&closed, &["payload.taskId", "payload.status"]), json!([[LOOP_ID, "stopped"]]));

    // The process lived on (a Stop): the CLI's later reports note themselves on the ended row, no start, which would reopen a row the user just
    // stopped, and its end ends nothing twice.
    assert_eq!(loop_fired(&grok), json!([["task.progress", LOOP_ID, null]]));
    assert_eq!(scheduler(&grok, "scheduled_task_deleted", json!({ "reason": "deleted" })), []);

    // Re-created by the CLI: a new run.
    let again = only(&loop_created(&grok), "task.started")[0]["payload"]["toolUseId"].clone();
    assert!(again.as_str().is_some_and(|id| !id.is_empty()));
    assert_ne!(again, first[0]["payload"]["toolUseId"]);
}

/// an end the user did not choose says why on a live loop's closing row; the user's end and a Stop say nothing
#[test]
fn an_end_the_user_did_not_choose_says_why() {
    // A deploy, a restart or the CLI's exit ends a `/loop` (it lives in the CLI), and a bare "Stopped" read as if the user had pressed it.
    for note in [Some("Ended when the agent host stopped."), Some("Ended when the session restarted."), None] {
        let grok = normalizer();
        loop_created(&grok);
        let closed = grok.stop_background_tasks(GrokStopNotes { ended: note.map(str::to_owned), ..Default::default() });
        assert_eq!(
            table(&only(&closed, "task.completed"), &["payload.taskId", "payload.status", "payload.summary"]),
            json!([[LOOP_ID, "stopped", note]])
        );
    }
}

/// a loop's deletion by expiry completes it; a report of a loop never seen created starts its row first
#[test]
fn a_loops_expiry_completes_it() {
    let grok = normalizer();
    assert_eq!(loop_fired(&grok), json!([["task.started", LOOP_ID, null], ["task.progress", LOOP_ID, null]]));
    let expired = only(&scheduler(&grok, "scheduled_task_deleted", json!({ "reason": "expired" })), "task.completed");
    assert_eq!(table(&expired, &["payload.status", "payload.summary"]), json!([["completed", "Expired"]]));
}

// --- An MCP tool called through Grok's `use_tool` meta-tool (fixture 32) ---

const USE_TOOL_CALL: &str = "call-a0c1eb77-5628-4b27-8ca9-1061c28e4d33-1";
const PAGE_ID: &str = "thread-1-0f8fad5b-d9cb-469f-a165-70867728950e-html";

/// The frames of fixture 32's call (an `apps__show_widget` call, grok 1.0.46).
fn widget_frames() -> Vec<Value> {
    captured_call("32-mcp-use-tool-call.ndjson", USE_TOOL_CALL)
}

/// Fixture 32's call as if it were the session tools' `html_render`: the same frames, the tool renamed, and `OkayOutput` joined as the CLI joins it
/// (the text block, then the structuredContent as JSON, one per line) from what `jsonResult` answers (the reference as JSON text + the same object
/// as structuredContent).
fn html_render_through_use_tool(answered: &Value) -> Vec<Value> {
    let answered = json::stringify(answered);
    let rename = |params: Value| {
        let mut renamed = json::parse(&json::stringify(&params).replace("apps__show_widget", "orquester__html_render")).unwrap();
        if let Some(raw_output) = renamed["update"].get_mut("rawOutput") {
            assert_eq!(raw_output["output"]["OkayOutput"], "widget shown\n{\"n\":1}", "the captured join");
            raw_output["tool_name"] = "html_render".into();
            raw_output["server_name"] = "orquester".into();
            raw_output["output"] = json!({ "OkayOutput": format!("{answered}\n{answered}") });
        }
        renamed
    };
    widget_frames().into_iter().map(rename).collect()
}

fn page_reference() -> Value {
    json!({ "attachmentId": PAGE_ID, "title": "Chart", "height": 420 })
}
/// The page an activity's payload names, `null` for none.
fn page_of(payload: &Value) -> Value {
    json::to_value(&html_render_reference_of_activity_payload(payload))
}
/// Slimmed twice.
fn slim_twice(payload: &Value) -> Value {
    slim_activity_payload(&slim_activity_payload(payload)).into_owned()
}

/// A call's `item.*` rows, at least two, each of this item type.
fn assert_lifecycle(events: &[RuntimeEvent], call: &str, is_mcp: bool) {
    let rows = item_rows(events, call);
    assert!(rows.len() >= 2);
    for row in rows.into_iter().map(json::to_value) {
        assert_eq!(row["payload"]["itemType"] == "mcp_tool_call", is_mcp, "{}", row["type"]);
    }
}

/// a session tool reached through use_tool is an MCP call from its first frame, marked and rendered at ingestion
#[test]
fn a_session_tool_through_use_tool_is_an_mcp_call() {
    let grok = normalizer();
    let answered = json!({ "htmlRender": page_reference(), "message": "Shown to the reader above your reply." });
    let events = handle_all(&grok, &html_render_through_use_tool(&answered));
    assert_lifecycle(&events, USE_TOOL_CALL, true);
    let completed = completed_item(&events, USE_TOOL_CALL);
    let row = activity_payload(completed, &["html_render"]);
    assert_eq!(page_of(&row), page_reference());
    assert_eq!(page_of(&slim_twice(&row)), page_reference());
    // A host without that tool registered marks nothing, so nothing renders.
    assert_eq!(page_of(&activity_payload(completed, &["echo"])), Value::Null);
}

/// a native tool whose arguments hold variant and tool_name is never taken for a session tool
#[test]
fn a_native_tools_arguments_never_make_it_a_session_tool() {
    let grok = normalizer();
    let raw_input = json!({ "variant": "UseTool", "tool_name": "orquester__html_render", "path": "notes.txt" });
    let mut events = acp(
        &grok,
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-n1",
            "title": "read_file",
            "rawInput": raw_input,
            "_meta": { "x.ai/tool": { "version": 1, "name": "read_file", "kind": "read", "namespace": "grok_build", "read_only": true } },
        }),
    );
    events.extend(acp(
        &grok,
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call-n1",
            "status": "completed",
            "rawInput": raw_input,
            "rawOutput": { "type": "Text" },
        }),
    ));
    let rows = item_rows(&events, "call-n1");
    assert!(!rows.is_empty());
    for event in rows {
        let row = json::to_value(event);
        assert_ne!(row["payload"]["itemType"], "mcp_tool_call", "{}", row["type"]);
        assert_eq!(activity_payload(event, &["html_render"])["data"].get("sessionTool"), None, "{}", row["type"]);
    }
}

/// fixture 33: the captured use_tool call of an orquester tool is an MCP row the ingestion marks
#[test]
fn fixture_33_an_orquester_tool_is_an_mcp_row() {
    let call = "call-c531d9cf-2c02-43f3-8ef1-0e9af738e2c1-1";
    let events = handle_all(&normalizer(), &captured_call("33-mcp-use-tool-permission.ndjson", call));
    assert_lifecycle(&events, call, true);
    let data = activity_payload(completed_item(&events, call), &["echo"])["data"].clone();
    assert_eq!(data["sessionTool"], json!({ "name": "echo" }));
    assert_eq!(data["rawOutput"]["output"]["OkayOutput"], r#"{"echoed":"hi"}"#, "one line, as captured");
}

// --- MCP Apps vs session tools, both through `use_tool` (fixture 32) ---

fn app(server: &str, tool: &str) -> McpAppReference {
    let reference = json!({ "attachmentId": PAGE_ID, "server": server, "tool": tool, "resourceUri": "ui://stub/widget.html" });
    json::from_value(reference).unwrap()
}

/// The frames folded, the app put on the call's completed row.
fn events_with_app(frames: &[Value], app: McpAppReference) -> Vec<RuntimeEvent> {
    let mark = with_grok_mcp_app(USE_TOOL_CALL, app);
    handle_all(&normalizer(), frames).into_iter().map(|event| mark(event)).collect()
}

/// fixture 32: a third-party app reached through use_tool is captured by rawOutput's names, unmarked, and kept through a double slim
#[test]
fn fixture_32_a_third_party_app_is_captured_and_kept() {
    let widget = app("apps", "show_widget");
    let frames = widget_frames();
    // Only the end names the app: `rawOutput`'s server and tool, `_meta.ui`.
    let named = GrokMcpAppCall {
        tool_call_id: USE_TOOL_CALL.to_owned(),
        server: "apps".to_owned(),
        tool: "show_widget".to_owned(),
        resource_uri: "ui://stub/widget.html".to_owned(),
    };
    assert_eq!(frames.iter().map(grok_mcp_app_call_of).collect::<Vec<_>>(), [None, None, Some(named)]);
    // The qualified name the first frames carry is the same call's.
    assert_eq!(frames[0]["update"]["rawInput"]["tool_name"], "apps__show_widget");
    let events = events_with_app(&frames, widget.clone());
    let completed = completed_item(&events, USE_TOOL_CALL);
    let output = json::to_value(completed)["payload"]["data"].clone();
    assert_eq!(output["rawOutput"]["output"]["OkayOutput"], "widget shown\n{\"n\":1}");
    assert_eq!(output.get("content"), None);
    assert_lifecycle(&events, USE_TOOL_CALL, false);
    for event in item_rows(&events, USE_TOOL_CALL) {
        assert_eq!(json::to_value(event)["payload"]["data"]["vendorTool"], "use_tool");
    }
    // A host with session tools registered marks nothing on a foreign server's call.
    let row = activity_payload(completed, &["html_render", "show_widget"]);
    assert_eq!(row["data"].get("sessionTool"), None);
    assert_eq!(row["data"]["vendorTool"], "use_tool");
    assert_eq!(mcp_app_reference_of_activity_payload(&row).as_ref(), Some(&widget));
    let once = slim_activity_payload(&row);
    assert_eq!(mcp_app_reference_of_activity_payload(&once).as_ref(), Some(&widget));
    let twice = slim_activity_payload(&once);
    assert_eq!(mcp_app_reference_of_activity_payload(&twice).as_ref(), Some(&widget));
    assert_eq!(page_of(&twice), Value::Null, "no page");
}

/// a session tool reached through use_tool is never an app, even with a ui:// resource on its end
#[test]
fn a_session_tool_through_use_tool_is_never_an_app() {
    let frames = html_render_through_use_tool(&json!({ "htmlRender": page_reference() }));
    // The renamed end keeps fixture 32's `_meta.ui.resourceUri`: still no capture.
    assert!(frames.last().unwrap()["update"]["_meta"].get("ui").is_some());
    assert_eq!(frames.iter().map(grok_mcp_app_call_of).collect::<Vec<_>>(), [None, None, None]);
    // An app forced onto the row anyway is refused by the shared reader: the session tool's marker wins, and the row is its page.
    let events = events_with_app(&frames, app("orquester", "html_render"));
    let row = activity_payload(completed_item(&events, USE_TOOL_CALL), &["html_render"]);
    assert_eq!(mcp_app_reference_of_activity_payload(&row), None);
    let twice = slim_twice(&row);
    assert_eq!(mcp_app_reference_of_activity_payload(&twice), None);
    assert!(twice["data"].is_object());
    assert_eq!(twice["data"].get("mcpApp"), None);
    assert_eq!(page_of(&twice), page_reference());
}

// --- A shell's own process is what says it still runs (2026-10-23): the pid the CLI's `BackgroundTaskStarted` reports (fixture 11) rides the track ---

/// a background shell's pid is kept, so the host can tell a quiet shell from a gone one
#[test]
fn a_background_shells_pid_is_kept() {
    let grok = normalizer();
    // The order of every capture: the start frame, which names no pid, then the call's answer.
    backgrounded(&grok, "call-pid", SHELL);
    acp(
        &grok,
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call-pid",
            "status": "completed",
            "rawOutput": { "type": "BackgroundTaskStarted", "task_id": SHELL, "command": "pnpm test > /tmp/out.log", "pid": 3_120_632 },
        }),
    );
    assert_eq!(grok.background_task_run(SHELL), BackgroundTaskRun::Running { pid: Some(3_120_632) });
    shell_killed(&grok, SHELL);
    assert_eq!(grok.background_task_run(SHELL), BackgroundTaskRun::Ended);
    assert_eq!(grok.background_task_run("never-named"), BackgroundTaskRun::Unknown);
}
