//! Port of apps/daemon/src/agent-host/adapters/grok/history.test.ts
//!
//! `projectHistory` (E6), replayed from the real `session/load` capture.
//!
//! Fixture `06-session-load-replay.ndjson` is a fresh process loading the session `02` created: the agent replays the transcript as
//! `session/update` frames with `_meta.isReplay: true` plus the xAI-private ones under `_x.ai/session/update`, the method name T3 does not
//! register, which is why an adapter that knows only `_x.ai/session_notification` sees none of the `turn_completed` rows that delimit the turns.
use crate::grok_rows::{activity_payload, completed_item, grok_normalizer, only, table, turn_cursor, with};
use orq_adapter_grok_2::agent_host::adapters::grok::history::{GrokHistoryCollector, ProjectHistoryDeps, project_grok_history};
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::{GrokEventStamp, GrokNormalizer};
use orq_agent_host_support_1::agent_host::host_protocol::CONTINUATION_PROMPT;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    HISTORICAL_RAW_SOURCE, ProviderThreadTurnSnapshot, RuntimeEvent, ThreadSnapshot, html_render_reference_of_activity_payload, slim_activity_payload,
};
use orq_html_preview_1::agent_host::adapters::grok::fixtures::{JsonRpcFrame, agent_frames, read_capture};
use rt::json;
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

fn project(turns: Vec<ProviderThreadTurnSnapshot>) -> Vec<RuntimeEvent> {
    let n = Cell::new(0);
    let stamp = move || {
        n.set(n.get() + 1);
        GrokEventStamp { event_id: format!("h{}", n.get()), created_at: "2026-09-21T00:00:00.000Z".to_owned() }
    };
    let deps = ProjectHistoryDeps { thread_id: "t1".to_owned(), stamp: Rc::new(stamp) };
    project_grok_history(&ThreadSnapshot { thread_id: "t1".to_owned(), turns }, &deps)
}

/// Between turns, as `session/load` replays into it.
fn loading() -> GrokNormalizer {
    grok_normalizer("t1", "session-1", turn_cursor(None))
}

/// One frame, routed as the session does.
fn route(normalizer: &GrokNormalizer, frame: &JsonRpcFrame) -> Vec<RuntimeEvent> {
    let params = frame.params.as_ref().unwrap_or(&Value::Null);
    match frame.method.as_deref() {
        Some("session/update") => normalizer.handle_session_update(params),
        Some(method @ ("_x.ai/session/update" | "_x.ai/session_notification")) => normalizer.handle_xai_notification(method, params),
        _ => Vec::new(),
    }
}

/// Fold the capture through a real normaliser, exactly as the session does.
fn history_from_capture(file: &str) -> Vec<ProviderThreadTurnSnapshot> {
    let normalizer = loading();
    for frame in agent_frames(&read_capture(file)) {
        route(&normalizer, &frame);
    }
    normalizer.history_turns()
}

/// A collector fed with JSON.
#[derive(Default)]
struct Replay(GrokHistoryCollector);

impl Replay {
    fn acp(&mut self, update: &Value) {
        self.0.observe_acp_update(update.as_object().unwrap());
    }
    fn xai(&mut self, update: &Value) {
        self.0.observe_xai_update(update.as_object().unwrap());
    }
    fn chunk(&mut self, kind: &str, text: &str) {
        self.acp(&json!({ "sessionUpdate": kind, "content": { "type": "text", "text": text } }));
    }
    fn user(&mut self, text: &str) {
        self.chunk("user_message_chunk", text);
    }
    fn agent(&mut self, text: &str) {
        self.chunk("agent_message_chunk", text);
    }
    fn thought(&mut self, text: &str) {
        self.chunk("agent_thought_chunk", text);
    }
    fn turn_completed(&mut self, prompt_id: &str) {
        self.xai(&json!({ "sessionUpdate": "turn_completed", "prompt_id": prompt_id }));
    }
    fn turns(&mut self) -> Vec<ProviderThreadTurnSnapshot> {
        self.0.snapshot_turns()
    }
    fn project(&mut self) -> Vec<RuntimeEvent> {
        project(self.turns())
    }
}

/// a live turn contributes nothing — its events are already in the host's log
#[test]
fn a_live_turn_contributes_nothing() {
    let items = vec![json!({ "kind": "observed_turn", "providerPromptId": "p1", "stopReason": "end_turn" })];
    assert_eq!(project(vec![ProviderThreadTurnSnapshot { id: "grok-turn-1".to_owned(), items }]), []);
}

/// each replayed turn projects started / items / completed, in order
#[test]
fn each_replayed_turn_projects_in_order() {
    let turn_id = "f8f85d1b-e6be-4e6c-9073-5ae82cd1b299";
    let events = project(history_from_capture("06-session-load-replay.ndjson"));
    let rows: Vec<Value> = events.iter().map(json::to_value).collect();
    let expected = json!([["turn.started"], ["item.completed"], ["item.completed"], ["item.completed"], ["turn.completed"]]);
    assert_eq!(table(&rows, &["type"]), expected);
    assert!(rows.iter().all(|row| row["turnId"] == turn_id && row["threadId"] == "t1"));

    let items = only(&events, "item.completed");
    assert_eq!(items[0]["payload"]["itemType"], "user_message");
    assert_eq!(items[0]["payload"]["detail"], "Reply with exactly: OK");
    // The replayed `agent_thought_chunk` comes back as the reasoning row the live stream built, between the prompt and the answer it led to.
    assert_eq!(items[1]["payload"]["itemType"], "reasoning");
    assert!(items[1]["payload"]["detail"].as_str().unwrap().starts_with(r#"The user wants me to reply with exactly "OK""#));
    assert_eq!(items[2]["payload"]["itemType"], "assistant_message");
    assert_eq!(items[2]["payload"]["detail"], "OK");
    assert!(items.iter().all(|item| item["payload"]["status"] == "completed"));
    let completed = &only(&events, "turn.completed")[0]["payload"];
    assert_eq!(completed["state"], "completed");
    assert_eq!(completed.get("stopReason"), Some(&Value::Null));
    assert_eq!(completed["tokenUsage"]["usageStatus"], "unavailable");
    assert_eq!(completed.get("totalCostUsd"), None);
    for row in &rows {
        assert_eq!(row["raw"]["source"], HISTORICAL_RAW_SOURCE);
        assert_eq!(row["raw"]["payload"], json!({ "turnId": turn_id }));
    }
}

/// a LIVE event never carries the historical marker
#[test]
fn a_live_event_never_carries_the_historical_marker() {
    // The two must stay distinguishable: everything the normaliser emits from a real frame keeps its own ACP/vendor source.
    let normalizer = grok_normalizer("t1", "session-1", turn_cursor(Some("turn-1")));
    normalizer.begin_turn();
    let frames = agent_frames(&read_capture("02-prompt-plain-text.ndjson"));
    let live: Vec<Value> = frames.iter().flat_map(|frame| route(&normalizer, frame)).map(|event| json::to_value(&event)).collect();
    assert!(!live.is_empty());
    assert!(live.iter().all(|event| event["raw"]["source"] != HISTORICAL_RAW_SOURCE));
}

// --- The collector's own rules ---

/// chunks accumulate and a turn_completed closes the turn under its prompt id
#[test]
fn chunks_accumulate_and_a_turn_completed_closes_the_turn() {
    let mut replay = Replay::default();
    replay.user("he");
    replay.user("llo");
    replay.agent("hi");
    replay.turn_completed("p1");
    let turns = replay.turns();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].id, "p1");
    assert_eq!(turns[0].items, [json!({ "kind": "user_message", "text": "hello" }), json!({ "kind": "assistant_message", "text": "hi" })]);
}

/// a replayed prompt loses the `Attached files:` block the adapter appended, from the whole message
#[test]
fn a_replayed_prompt_loses_the_attached_files_block() {
    // The replay echoes the text the adapter SENT, suffix included (`attachment_lines.rs`). The chunk boundary sits inside the block's path on
    // purpose: stripped chunk by chunk, the first chunk alone reads as a block and ".xlsx" is left behind.
    let mut replay = Replay::default();
    replay.user("hello\n\nAttached files:\n- q3.xlsx: /a/q3");
    replay.user(".xlsx");
    replay.agent("ok");
    replay.turn_completed("p1");
    // An attachment-only prompt: the block is all the user sent, and a replay has no attachment chips to show instead, so it stays.
    replay.user("Attached files:\n- notes.txt: /a/notes.txt");
    replay.agent("read it");
    replay.turn_completed("p2");
    let rows = table(&only(&replay.project(), "item.completed"), &["turnId", "payload.itemType", "payload.detail"]);
    let expected = json!([
        ["p1", "user_message", "hello"],
        ["p1", "assistant_message", "ok"],
        ["p2", "user_message", "Attached files:\n- notes.txt: /a/notes.txt"],
        ["p2", "assistant_message", "read it"],
    ]);
    assert_eq!(rows, expected);
}

/// a replayed goal <system-reminder> projects as the /goal that set it, and the goal rows project nothing
#[test]
fn a_replayed_goal_reminder_projects_as_its_goal_command() {
    // Goals §6.3 items 4–5, shaped on a real goal session (fixtures README observation 57): the goal's `goal_updated` rows arrive BEFORE its user
    // message, and that message is a ~6 KB reminder block, never what the user typed. Text invented.
    let objective = "Audit every request handler for cross-clinic data access and fix each hole.";
    let block = format!(
        "<system-reminder>\nA goal has been set: {objective}\n\nYou are working directly on this goal across multiple turns. Deliver\n\
         EVERYTHING the user asked for yourself — no follow-up questions, no manual\nsteps left for the user.\n\n\
         Plan: /home/sessions/goal/plan.md\n\nStart now.\n</system-reminder>\n\n"
    );
    let goal_row = |fields: Value| {
        let base = json!({
            "sessionUpdate": "goal_updated",
            "goal_id": "3f6b2c1e-8a4d-4f0b-9c2e-7d5a1b9e0c44",
            "objective": objective,
            "status": "active",
            "phase": "executing",
            "tokens_used": 0,
            "elapsed_ms": 0,
            "total_worker_rounds": 0,
            "last_event": "goal_created",
            "last_event_timestamp": "2026-09-24T09:00:00.622415836+00:00",
        });
        with(base, fields)
    };
    let normalizer = loading();
    let replay = |method: &str, update: Value| {
        let params = json!({ "sessionId": "s", "update": update, "_meta": { "eventId": "s-1", "isReplay": true } });
        let events =
            if method == "session/update" { normalizer.handle_session_update(&params) } else { normalizer.handle_xai_notification(method, &params) };
        assert_eq!(events, [], "replay emits nothing as it arrives");
    };
    let private = "_x.ai/session/update";
    replay(private, goal_row(json!({})));
    replay(private, goal_row(json!({ "planning": true })));
    replay("session/update", json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "text", "text": block } }));
    replay("session/update", json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "On it." } }));
    replay(private, goal_row(json!({ "status": "complete", "phase": "idle", "last_event": "goal_completed", "total_worker_rounds": 2 })));
    replay(private, json!({ "sessionUpdate": "turn_completed", "prompt_id": "p1", "stop_reason": "end_turn" }));

    let events = project(normalizer.history_turns());
    assert!(only(&events, "thread.goal.updated").is_empty(), "a replayed goal is the past: never a goal row");
    let rows = table(&only(&events, "item.completed"), &["payload.itemType", "payload.detail"]);
    assert_eq!(rows, json!([["user_message", format!("/goal {objective}")], ["assistant_message", "On it."]]));
    assert!(!json::stringify(&events).contains("You are working directly on this goal"), "the block is never rendered");
}

/// The detail of the one message replayed as `text`.
fn detail_of_replayed(text: &str) -> Value {
    let mut replay = Replay::default();
    replay.user(text);
    replay.turn_completed("p1");
    only(&replay.project(), "item.completed")[0]["payload"]["detail"].clone()
}

/// text after a replayed goal block survives beneath the /goal line, its attachment block stripped
#[test]
fn text_after_a_replayed_goal_block_survives() {
    let text = "<system-reminder>\nA goal has been set: Fix the audit\n\nYou are working directly on this goal across multiple turns.\n\
                </system-reminder>\n\nAlso keep the changelog current.\n\nAttached files:\n- notes.txt: /a/notes.txt";
    assert_eq!(detail_of_replayed(text), "/goal Fix the audit\n\nAlso keep the changelog current.");
}

/// a reminder that is not a goal block projects as it was replayed
#[test]
fn a_reminder_that_is_not_a_goal_block_is_kept() {
    let text = "<system-reminder>\nThe user switched models.\n</system-reminder>";
    assert_eq!(detail_of_replayed(text), text);
}

/// an unterminated replay tail preserves its user message
#[test]
fn an_unterminated_tail_preserves_its_user_message() {
    let mut replay = Replay::default();
    replay.user("q");
    let turns = replay.turns();
    assert_eq!(turns.len(), 1);
    assert!(!turns[0].id.is_empty());
    assert_eq!(turns[0].items, [json!({ "kind": "user_message", "text": "q" })]);
}

/// non-text content and an id-less tool call are ignored, never thrown on
#[test]
fn non_text_content_and_an_id_less_call_are_ignored() {
    let mut replay = Replay::default();
    replay.acp(&json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "image", "data": "…" } }));
    replay.acp(&json!({ "sessionUpdate": "tool_call", "toolCallId": "" }));
    replay.acp(&json!({ "sessionUpdate": "session_info_update", "title": "ignored" }));
    replay.xai(&json!({ "sessionUpdate": "hook_execution" }));
    assert!(replay.turns().is_empty());
}

// --- A replayed call is one row, in the order the turn wrote it ---

const EDIT_CALL: &str = "call-5e2b7a10-0c4d-4b8e-9a61-3f2d8c7e1b90-0";

/// The frames a `search_replace` call leaves in a session's persisted update log (what `session/load` replays), shaped on the CLI 1.0.46 log of a
/// real session: the `tool_call` names only the vendor tool, the first update adds ACP's `kind`, a readable title and the file, the last one the
/// status and the outcome. Paths and text invented.
fn edit_frames() -> [Value; 3] {
    let meta = json!({
        "x.ai/tool": { "version": 1, "name": "search_replace", "kind": "edit", "namespace": "grok_build", "label": "Edit", "read_only": false }
    });
    [
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": EDIT_CALL,
            "title": "search_replace",
            "rawInput": { "file_path": "/w/p/README.md", "old_string": "teh", "new_string": "the" },
            "_meta": meta,
        }),
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": EDIT_CALL,
            "kind": "edit",
            "title": "Edit `/w/p/README.md`",
            "locations": [{ "path": "/w/p/README.md" }],
            "rawInput": { "variant": "SearchReplace", "file_path": "/w/p/README.md", "old_string": "teh", "new_string": "the" },
            "_meta": meta,
        }),
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": EDIT_CALL,
            "status": "completed",
            "content": [{ "type": "diff", "path": "/w/p/README.md", "oldText": "teh", "newText": "the" }],
            "rawOutput": { "replacements": 1 },
        }),
    ]
}

/// a replayed call's frames fold into ONE row, typed and titled as the live path writes it
#[test]
fn a_replayed_calls_frames_fold_into_one_row() {
    let mut replay = Replay::default();
    replay.user("fix the typo");
    replay.thought("A one-word fix.");
    replay.agent("Fixing it.");
    for frame in edit_frames() {
        replay.acp(&frame);
    }
    replay.thought("Done; ");
    replay.thought("report it.");
    replay.agent("Fixed.");
    replay.turn_completed("p1");

    let items = only(&replay.project(), "item.completed");
    let shown = |item: &Value| {
        let kind = &item["payload"]["itemType"];
        json!([kind, if kind == "file_change" { &item["itemId"] } else { &item["payload"]["detail"] }])
    };
    let expected = json!([
        ["user_message", "fix the typo"],
        ["reasoning", "A one-word fix."],
        ["assistant_message", "Fixing it."],
        ["file_change", EDIT_CALL],
        ["reasoning", "Done; report it."],
        ["assistant_message", "Fixed."],
    ]);
    assert_eq!(items.iter().map(shown).collect::<Value>(), expected, "the order the turn wrote, one row for the call's three frames");
    let edit = &items[3]["payload"];
    assert_eq!(edit["status"], "completed");
    assert_eq!(edit["title"], "Edit `/w/p/README.md`", "the latest title, not the bare tool name");
    let data = &edit["data"];
    assert_eq!(data["toolUseId"], EDIT_CALL);
    assert_eq!(data["kind"], "edit");
    assert_eq!(data["vendorTool"], "search_replace");
    assert_eq!(data["locations"], json!([{ "path": "/w/p/README.md" }]));
    assert_eq!(data["content"], json!([{ "type": "diff", "path": "/w/p/README.md", "oldText": "teh", "newText": "the" }]));
    assert_eq!(data["rawOutput"], json!({ "replacements": 1 }));
    assert_eq!(data["rawInput"]["variant"], "SearchReplace");
    // Every message carries its whole text in `data.text`, which ingestion prefers to `detail` for a replayed message.
    for item in items.iter().filter(|item| item["payload"]["itemType"] != "file_change") {
        assert!(item["payload"]["detail"].is_string());
        assert_eq!(item["payload"]["data"]["text"], item["payload"]["detail"]);
    }
}

/// a replayed shell is a command row; a call the replay never saw end is closed failed
#[test]
fn a_replayed_shell_is_a_command_row_and_a_cut_call_failed() {
    let mut replay = Replay::default();
    replay.user("run it");
    let shell =
        json!({ "version": 1, "name": "run_terminal_command", "kind": "execute", "namespace": "grok_build", "label": "Run", "read_only": false });
    replay.acp(&json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call-sh",
        "title": "run_terminal_command",
        "rawInput": { "command": "npm test" },
        "_meta": { "x.ai/tool": shell },
    }));
    replay.acp(&json!({ "sessionUpdate": "tool_call_update", "toolCallId": "call-sh", "status": "completed" }));
    let read = json!({ "version": 1, "name": "read_file", "kind": "read", "namespace": "grok_build", "label": "Read", "read_only": true });
    replay.acp(&json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call-cut",
        "title": "read_file",
        "rawInput": { "target_file": "/w/p/a.js" },
        "_meta": { "x.ai/tool": read },
    }));
    replay.xai(&json!({ "sessionUpdate": "turn_completed", "prompt_id": "p1", "stop_reason": "cancelled" }));

    let mut tools = only(&replay.project(), "item.completed");
    tools.retain(|item| item["itemId"].as_str().is_some_and(|id| id.starts_with("call-")));
    let expected = json!([["call-sh", "command_execution", "completed", "npm test"], ["call-cut", "dynamic_tool_call", "failed", "read_file"]]);
    assert_eq!(table(&tools, &["itemId", "payload.itemType", "payload.status", "payload.detail"]), expected);
}

/// a replayed spawn_subagent call is an agent launch row
#[test]
fn a_replayed_spawn_subagent_call_is_a_launch_row() {
    let mut replay = Replay::default();
    let spawn =
        json!({ "version": 1, "name": "spawn_subagent", "kind": "other", "namespace": "grok_build", "label": "Spawn Subagent", "read_only": false });
    replay.acp(&json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call-spawn",
        "title": "spawn_subagent",
        "rawInput": { "description": "look around" },
        "_meta": { "x.ai/tool": spawn },
    }));
    replay.acp(&json!({ "sessionUpdate": "tool_call_update", "toolCallId": "call-spawn", "status": "completed" }));
    replay.turn_completed("p1");
    assert_eq!(only(&replay.project(), "item.completed")[0]["payload"]["itemType"], "collab_agent_tool_call");
}

/// a call id seen in an earlier turn opens a new row in the next one
#[test]
fn a_call_id_of_an_earlier_turn_opens_a_new_row() {
    let mut replay = Replay::default();
    let call = |id: &str, title: &str| json!({ "sessionUpdate": "tool_call", "toolCallId": id, "title": title, "status": "completed" });
    replay.acp(&call("call-1", "a"));
    replay.turn_completed("p1");
    replay.acp(&call("call-fresh", "fresh"));
    replay.acp(&call("call-1", "b"));
    replay.turn_completed("p2");
    let titles = |turn: &ProviderThreadTurnSnapshot| turn.items.iter().map(|item| item["title"].clone()).collect::<Value>();
    let turns: Value = replay.turns().iter().map(|turn| json!([turn.id, titles(turn)])).collect();
    assert_eq!(turns, json!([["p1", ["a"]], ["p2", ["fresh", "b"]]]));
}

// --- A session tool reached through `use_tool`, re-projected (fixture 32) ---

const USE_TOOL_CALL: &str = "call-a0c1eb77-5628-4b27-8ca9-1061c28e4d33-1";

/// Fixture 32's call frames, as `session/load` replays them (the `session/update` bodies); with an `okay_output`, renamed to the session tools'
/// `html_render` and answering it.
fn use_tool_updates(okay_output: Option<&str>) -> Vec<Value> {
    let frames = agent_frames(&read_capture("32-mcp-use-tool-call.ndjson"));
    let updates = frames.into_iter().filter(|frame| frame.method.as_deref() == Some("session/update")).map(|frame| frame.params.unwrap()["update"].clone());
    let rename = |update: Value| {
        let Some(okay_output) = okay_output else { return update };
        let mut renamed = json::parse(&json::stringify(&update).replace("apps__show_widget", "orquester__html_render")).unwrap();
        if renamed.get("rawOutput").is_some() {
            renamed["rawOutput"] =
                json!({ "type": "MCP", "tool_name": "html_render", "server_name": "orquester", "output": { "OkayOutput": okay_output } });
        }
        renamed
    };
    updates.map(rename).collect()
}

/// The one row the call projects.
fn projected_call(updates: &[Value]) -> RuntimeEvent {
    let mut replay = Replay::default();
    replay.user("chart it");
    for update in updates {
        replay.acp(update);
    }
    replay.turn_completed("p1");
    completed_item(&replay.project(), USE_TOOL_CALL).clone()
}

/// a replayed session tool reached through use_tool is an MCP row the ingestion marks, its page found
#[test]
fn a_replayed_session_tool_through_use_tool_is_an_mcp_row() {
    let reference = json!({ "attachmentId": "t1-0f8fad5b-d9cb-469f-a165-70867728950e-html", "title": "Chart", "height": 420 });
    let answer = json::stringify(&json!({ "htmlRender": reference, "message": "Shown to the reader above your reply." }));
    let row = projected_call(&use_tool_updates(Some(&format!("{answer}\n{answer}"))));
    let payload = &json::to_value(&row)["payload"];
    assert_eq!(payload["itemType"], "mcp_tool_call");
    assert_eq!(payload["data"]["vendorTool"], "use_tool");
    let activity = activity_payload(&row, &["html_render"]);
    assert_eq!(activity["data"]["sessionTool"], json!({ "name": "html_render" }));
    let page = |payload: &Value| json::to_value(&html_render_reference_of_activity_payload(payload));
    assert_eq!(page(&activity), reference);
    assert_eq!(page(&slim_activity_payload(&slim_activity_payload(&activity))), reference);
}

/// a replayed use_tool call of another server stays the row it was
#[test]
fn a_replayed_use_tool_call_of_another_server_stays_its_row() {
    let row = projected_call(&use_tool_updates(None));
    assert_ne!(json::to_value(&row)["payload"]["itemType"], "mcp_tool_call");
    let activity = activity_payload(&row, &["html_render", "show_widget"]);
    assert!(activity["data"].is_object());
    assert_eq!(activity["data"].get("sessionTool"), None);
}

/// a background end the CLI wakes the agent with is the live task row, never a user bubble
#[test]
fn a_background_end_is_its_task_row_never_a_user_bubble() {
    // Shapes from real `updates.jsonl` replays: the CLI's own wake prompt is a `user_message_chunk` marked `hideFromScrollback`, and the end itself
    // is the `subagent_finished` / `task_completed` row recorded before it.
    let mut replay = Replay::default();
    replay.user("audit it");
    replay.agent("Spawned.");
    replay.turn_completed("p1");
    replay.xai(&json!({
        "sessionUpdate": "subagent_finished",
        "subagent_id": "01a0d90c-575a-7432-8ce9-bbbab47c83cc",
        "status": "completed",
        "output": "sub-ok",
        "will_wake": true,
    }));
    replay.xai(&json!({
        "sessionUpdate": "task_completed",
        "task_snapshot": { "task_id": "call-1-0", "output": "bg-done\n", "exit_code": 2, "explicitly_killed": false },
    }));
    let reminder = "<system-reminder>\nWhile you were idle, 1 background subagent completed:\n</system-reminder>";
    replay.acp(&json!({
        "sessionUpdate": "user_message_chunk",
        "content": { "type": "text", "text": reminder },
        "_meta": { "modelId": "grok-4.7", "promptIndex": 1, "hideFromScrollback": true },
    }));
    replay.acp(&json!({
        "sessionUpdate": "user_message_chunk",
        "content": { "type": "text", "text": "<monitor-event task_id=\"m1\">\n[tick watch] tick 1\n</monitor-event>" },
        "_meta": { "hideFromScrollback": true },
    }));
    replay.agent("It passed.");
    replay.turn_completed("subagent-completed-1");

    let events = replay.project();
    let mut items = only(&events, "item.completed");
    items.retain(|item| item["payload"]["itemType"] == "user_message");
    assert_eq!(table(&items, &["payload.data.text"]), json!([["audit it"]]));

    let ends = only(&events, "task.completed");
    assert_eq!(
        table(&ends, &["turnId", "raw.source", "payload"]),
        json!([
            [
                "subagent-completed-1",
                HISTORICAL_RAW_SOURCE,
                { "taskId": "01a0d90c-575a-7432-8ce9-bbbab47c83cc", "status": "completed", "taskType": "subagent", "summary": "sub-ok" },
            ],
            ["subagent-completed-1", HISTORICAL_RAW_SOURCE, { "taskId": "call-1-0", "status": "failed", "summary": "bg-done", "exitCode": 2 }],
        ])
    );
}

/// the host's own prompt after a restart replays as nothing, never as the user's words
#[test]
fn the_hosts_own_prompt_replays_as_nothing() {
    let mut replay = Replay::default();
    replay.user(CONTINUATION_PROMPT);
    replay.agent("Resuming.");
    replay.turn_completed("p1");
    assert_eq!(table(&only(&replay.project(), "item.completed"), &["payload.itemType"]), json!([["assistant_message"]]));
}
