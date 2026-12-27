//! Port of apps/daemon/src/agent-host/adapters/claude/project-history.test.ts
//!
//! Projecting the native transcript into a timeline (E6).
//!
//! The content is real: fixture 11 is the resume-and-fork capture, replayed through the normaliser to build the turns a `read_thread` would
//! hold, and those turns are then projected. Fixture 11 is also the capture that proves why this exists: `replayUuids: []`, a resume puts
//! nothing on the stream.
use super::*;
use orq_adapter_claude_3::agent_host::adapters::claude::fixtures::{
    FixtureLineKind, counting_ids, fixed_clock, read_claude_fixture, replay_claude_fixture,
};
use orq_adapter_claude_4::agent_host::adapters::claude::rollback::{ClaudeHistoryMessage, group_claude_history_turns};
use orq_agent_host_support_1::agent_host::host_protocol::CONTINUATION_PROMPT;
use orq_api_agent_chat_13::api_pkg::agent_chat::{HISTORICAL_RAW_SOURCE, ProviderThreadTurnSnapshot};
use std::collections::HashMap;

/// The projected events as JSON.
fn project(snapshot: &ThreadSnapshot) -> Vec<Value> {
    let deps = ProjectHistoryDeps { clock: fixed_clock(None), ids: counting_ids() };
    project_claude_history(snapshot, &deps).iter().map(json::to_value).collect()
}

/// One turn, `turn-1`, of these items.
fn project_turn(items: Value) -> Vec<Value> {
    let turn = ProviderThreadTurnSnapshot { id: "turn-1".to_owned(), items: items.as_array().unwrap().clone() };
    project(&ThreadSnapshot { thread_id: "t".to_owned(), turns: vec![turn] })
}

fn history(rows: Value) -> Vec<ClaudeHistoryMessage> {
    json::from_value(rows).unwrap()
}

/// A native transcript, grouped into its turns.
fn project_transcript(rows: Value) -> Vec<Value> {
    project(&ThreadSnapshot { thread_id: "t".to_owned(), turns: group_claude_history_turns(&history(rows)) })
}

fn all_of<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|event| event["type"] == kind).collect()
}

fn items_of<'a>(events: &'a [Value], item_type: &str) -> Vec<&'a Value> {
    all_of(events, "item.completed").into_iter().filter(|event| event["payload"]["itemType"] == item_type).collect()
}

fn item<'a>(events: &'a [Value], item_id: &str) -> &'a Value {
    all_of(events, "item.completed").into_iter().find(|event| event["itemId"] == item_id).expect("an item row")
}

fn user_texts(events: &[Value]) -> Vec<&Value> {
    items_of(events, "user_message").into_iter().map(|event| &event["payload"]["data"]["text"]).collect()
}

/// The turns a `read_thread` would hold for this capture: what the CLI streamed back (from the normaliser) with each turn's human prompt at its
/// head, which is what a native transcript contains and the live stream never does.
fn snapshot_from_fixture(name: &str) -> ThreadSnapshot {
    let mut prompts: HashMap<String, Value> = HashMap::new();
    for line in read_claude_fixture(name) {
        if line.kind != FixtureLineKind::Input {
            continue;
        }
        if let Some(uuid) = line.data["uuid"].as_str() {
            prompts.insert(uuid.to_owned(), line.data["message"].clone());
        }
    }
    let turns = replay_claude_fixture(name).normalizer.turns.take();
    let with_prompt = |turn: ProviderThreadTurnSnapshot| ProviderThreadTurnSnapshot {
        items: prompts.get(&turn.id).cloned().into_iter().chain(turn.items).collect(),
        id: turn.id,
    };
    ThreadSnapshot { thread_id: "thread-fixture".to_owned(), turns: turns.into_iter().map(with_prompt).collect() }
}

fn resume_and_fork() -> ThreadSnapshot {
    snapshot_from_fixture("11-resume-and-fork.ndjson")
}

// Fixture 11 (resume and fork)

/// "projects one turn.started/turn.completed pair per turn"
#[test]
fn projects_one_pair_per_turn() {
    let snapshot = resume_and_fork();
    assert!(snapshot.turns.len() >= 2, "the capture must hold turns to project");
    let events = project(&snapshot);
    let started = all_of(&events, "turn.started");
    let completed = all_of(&events, "turn.completed");
    assert_eq!(completed.len(), snapshot.turns.len());
    let started: Vec<_> = started.iter().map(|event| event["turnId"].as_str().unwrap()).collect();
    let turns: Vec<_> = snapshot.turns.iter().map(|turn| turn.id.as_str()).collect();
    assert_eq!(started, turns);
    // Every turn is settled, and none claims token totals a transcript cannot know.
    for event in completed {
        let payload = &event["payload"];
        assert_eq!(payload["state"], "completed");
        assert_eq!(payload["tokenUsage"]["usageStatus"], "unavailable");
        assert_eq!(payload["tokenUsage"]["hasSubagents"], false);
        assert!(payload.get("totalCostUsd").is_none());
    }
}

/// "stamps every event as historical, never as a live frame"
#[test]
fn stamps_every_event_as_historical() {
    let events = project(&resume_and_fork());
    assert!(!events.is_empty());
    for event in &events {
        assert_eq!(event["raw"]["source"], HISTORICAL_RAW_SOURCE, "{}", event["type"]);
        assert_eq!(event["threadId"], "thread-fixture");
    }
    // Nothing that could move a live turn or open a card.
    for kind in ["request.opened", "user-input.requested", "session.started", "session.exited"] {
        assert_eq!(all_of(&events, kind).len(), 0, "{kind}");
    }
}

/// "carries the messages' text on item.completed rows"
#[test]
fn carries_the_messages_text() {
    let events = project(&resume_and_fork());
    let user = items_of(&events, "user_message");
    let assistant = items_of(&events, "assistant_message");
    assert!(user.len() >= 2, "the capture's prompts must appear");
    assert!(assistant.len() >= 2, "the capture's replies must appear");
    for event in user.iter().chain(&assistant) {
        assert_eq!(event["payload"]["status"], "completed");
        assert!(!event["payload"]["data"]["text"].as_str().unwrap().is_empty());
        assert!(!event["payload"]["detail"].as_str().unwrap().is_empty());
    }
    // The model's answers from the capture survive the round trip.
    let replies: Vec<_> = assistant.iter().map(|event| event["payload"]["data"]["text"].as_str().unwrap()).collect();
    assert!(replies.join(" ").contains("ZEBRA"), "{replies:?}");

    // Assistant text also arrives as a delta, exactly as the live path emits it, and on the same item id.
    let deltas: Vec<_> = all_of(&events, "content.delta").into_iter().filter(|event| event["payload"]["streamKind"] == "assistant_text").collect();
    assert!(deltas.len() >= assistant.len());
    assert!(deltas.iter().all(|delta| assistant.iter().any(|item| item["itemId"] == delta["itemId"])));
}

// Shapes

fn tool_turn() -> Vec<Value> {
    project_turn(json!([
        { "role": "user", "content": [{ "type": "text", "text": "read a.txt" }] },
        {
            "role": "assistant",
            "model": "claude-sonnet-5",
            "content": [
                { "type": "thinking", "thinking": "The file is small." },
                { "type": "text", "text": "Reading it." },
                { "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "cat a.txt" } }
            ]
        },
        { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "alpha", "is_error": false }] },
        { "role": "assistant", "content": [{ "type": "text", "text": "alpha" }] }
    ]))
}

/// "pairs a tool_use with its tool_result on one item keyed by the tool-use id"
#[test]
fn pairs_a_tool_use_with_its_result() {
    let events = tool_turn();
    let tools = items_of(&events, "command_execution");
    assert_eq!(tools.len(), 1);
    let tool = tools[0];
    assert_eq!(tool["itemId"], "toolu_1");
    assert_eq!(tool["providerRefs"]["providerItemId"], "toolu_1");
    assert_eq!(tool["payload"]["status"], "completed");
    assert_eq!(tool["payload"]["title"], "Command run");
    let data = &tool["payload"]["data"];
    assert_eq!(data["toolUseId"], "toolu_1");
    assert_eq!(data["toolName"], "Bash");
    assert_eq!(data["input"], json!({ "command": "cat a.txt" }));
    assert!(data["result"].is_object());
    // One row, not two: the call spans two transcript items.
    assert_eq!(all_of(&events, "item.started").len(), 0);
}

/// "projects reasoning as a reasoning row plus a summary delta"
#[test]
fn projects_reasoning() {
    let events = tool_turn();
    let reasoning = items_of(&events, "reasoning");
    assert_eq!(reasoning.len(), 1);
    assert_eq!(reasoning[0]["payload"]["data"]["text"], "The file is small.");
    let deltas = all_of(&events, "content.delta");
    let summary: Vec<_> = deltas.into_iter().filter(|event| event["payload"]["streamKind"] == "reasoning_summary_text").collect();
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0]["itemId"], reasoning[0]["itemId"]);
}

/// "carries the turn's model onto turn.started"
#[test]
fn carries_the_model() {
    assert_eq!(all_of(&tool_turn(), "turn.started")[0]["payload"]["model"], "claude-sonnet-5");
}

/// "closes a tool call whose result never arrived rather than leaving it live"
#[test]
fn closes_a_tool_call_without_a_result() {
    let events = project_turn(json!([
        { "role": "user", "content": [{ "type": "text", "text": "go" }] },
        { "role": "assistant", "content": [{ "type": "tool_use", "id": "toolu_9", "name": "Bash", "input": { "command": "sleep 99" } }] }
    ]));
    assert_eq!(item(&events, "toolu_9")["payload"]["status"], "failed");
}

/// "renders a CLI denial as declined, not as a plain failure"
#[test]
fn renders_a_cli_denial_as_declined() {
    let denial = "<tool_use_error>Blocked: sleep 120</tool_use_error>";
    let events = project_turn(json!([
        { "role": "user", "content": [{ "type": "text", "text": "go" }] },
        { "role": "assistant", "content": [{ "type": "tool_use", "id": "toolu_d", "name": "Bash", "input": { "command": "sleep 120" } }] },
        { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_d", "content": denial, "is_error": true }] }
    ]));
    let tool = item(&events, "toolu_d");
    assert_eq!(tool["payload"]["status"], "declined");
    assert!(tool["payload"]["data"]["deniedReason"].as_str().unwrap().contains("Blocked"));
}

/// "survives a string `content`, which is what a compacted thread holds"
#[test]
fn survives_a_string_content() {
    let events = project_turn(json!([{ "role": "user", "content": "This session is being continued from a previous…" }]));
    let item = all_of(&events, "item.completed")[0];
    assert_eq!(item["payload"]["itemType"], "user_message");
    assert!(item["payload"]["data"]["text"].as_str().unwrap().starts_with("This session"));
}

/// "replays a prompt without the `Attached files:` block the adapter appended to it"
///
/// The transcript keeps the text the adapter SENT, suffix included (`attachment_lines.rs`); the bubble is the user's own text. The agent's text
/// was never the adapter's, so a block it wrote stays.
#[test]
fn replays_a_prompt_without_the_attachment_block() {
    let events = project_turn(json!([
        { "role": "user", "content": [{ "type": "text", "text": "hello\n\nAttached files:\n- q3.xlsx: /a/q3.xlsx" }] },
        { "role": "assistant", "content": [{ "type": "text", "text": "read\n\nAttached files:\n- q3.xlsx: /a/q3.xlsx" }] }
    ]));
    let user = items_of(&events, "user_message")[0];
    assert_eq!(user["payload"]["detail"], "hello");
    assert_eq!(user["payload"]["data"], json!({ "text": "hello" }));
    let assistant = items_of(&events, "assistant_message")[0];
    assert_eq!(assistant["payload"]["data"]["text"], "read\n\nAttached files:\n- q3.xlsx: /a/q3.xlsx");
}

const ATTACHMENT_BLOCK: &str = "Attached files:\n- q3.xlsx: /a/q3.xlsx";

/// "keeps the block of an attachment-only prompt, the turn's only evidence in a replay"
///
/// What `build_user_message` sends when the user sent nothing but a file: a replay carries no attachments, so there are no chips to show
/// instead.
#[test]
fn keeps_the_block_of_an_attachment_only_prompt() {
    let events = project_turn(json!([
        { "role": "user", "content": [{ "type": "text", "text": ATTACHMENT_BLOCK }] },
        { "role": "assistant", "content": [{ "type": "text", "text": "ok" }] }
    ]));
    assert_eq!(items_of(&events, "user_message")[0]["payload"]["data"], json!({ "text": ATTACHMENT_BLOCK }));
}

/// "shows the command block, not the block-only leading text, of a dispatch with attachments and no prose"
///
/// `build_user_message` sends the block as a leading text block of its own and keeps the command block last (§4.5). Per block that leading block
/// is a whole message and the strip keeps it; per MESSAGE the command block is the user's text, and ingestion keeps one user message per turn, so
/// the block was the bubble and `/review` never showed.
#[test]
fn shows_the_command_block_of_a_dispatch_with_attachments() {
    let events = project_turn(json!([
        { "role": "user", "content": [{ "type": "text", "text": ATTACHMENT_BLOCK }, { "type": "text", "text": "/review" }] },
        { "role": "assistant", "content": [{ "type": "text", "text": "ok" }] }
    ]));
    let user = items_of(&events, "user_message");
    assert_eq!(user.len(), 1, "exactly one user row");
    assert_eq!(user[0]["payload"]["detail"], "/review");
    assert_eq!(user[0]["payload"]["data"], json!({ "text": "/review" }));
}

/// "keeps a block-only text block that is the message's only text when an image block sits beside it"
///
/// An attachment-only prompt with an image: the image is a block of its own, not text, so the block is still all the user sent (§4.5).
#[test]
fn keeps_a_block_only_text_beside_an_image() {
    let image = json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBOR" } });
    let events = project_turn(json!([
        { "role": "user", "content": [image, { "type": "text", "text": ATTACHMENT_BLOCK }] },
        { "role": "assistant", "content": [{ "type": "text", "text": "ok" }] }
    ]));
    let user = items_of(&events, "user_message");
    assert_eq!(user.len(), 1);
    assert_eq!(user[0]["payload"]["data"], json!({ "text": ATTACHMENT_BLOCK }));
}

/// "projects nothing for a turn with nothing projectable"
#[test]
fn projects_nothing_for_an_empty_turn() {
    assert_eq!(project_turn(json!([{ "type": "system" }])), Vec::<Value>::new());
    assert_eq!(project(&ThreadSnapshot { thread_id: "t".to_owned(), turns: Vec::new() }), Vec::<Value>::new());
}

// Grouping a native transcript

/// "opens a turn at each human prompt and drops the preamble"
#[test]
fn opens_a_turn_at_each_prompt() {
    let turns = group_claude_history_turns(&history(json!([
        { "type": "system", "uuid": "s1", "message": { "notice": "boot" } },
        row("user", "turn-a", json!([{ "type": "text", "text": "one" }])),
        row("assistant", "a1", json!([{ "type": "text", "text": "ok" }])),
        row("user", "tr1", json!([{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "x" }])),
        row("user", "turn-b", json!([{ "type": "text", "text": "two" }]))
    ])));
    let ids: Vec<_> = turns.iter().map(|turn| turn.id.as_str()).collect();
    assert_eq!(ids, ["turn-a", "turn-b"]);
    // The tool result belongs to the turn it answered, not to a new one.
    assert_eq!(turns[0].items.len(), 3);
    assert_eq!(turns[1].items.len(), 1);
}

/// A transcript row.
fn row(role: &str, uuid: &str, content: Value) -> Value {
    json!({ "type": role, "uuid": uuid, "parent_tool_use_id": null, "message": { "role": role, "content": content } })
}

fn text_row(role: &str, uuid: &str, text: &str) -> Value {
    row(role, uuid, json!([{ "type": "text", "text": text }]))
}

// A compaction summary is a marker, not a user turn

/// "replays it as the compaction marker, carrying the summary"
///
/// The row the CLI writes into its own transcript for the summary it generated: `type: "user"`, plain-string content, and `isCompactSummary`. On
/// the live stream the same text arrives as the synthetic frame the normaliser folds onto the boundary; here it is all that is left of it.
#[test]
fn replays_a_compaction_summary_as_the_marker() {
    let summary = "This session is being continued from a previous conversation that ran out of context.\n\n1. We fixed the composer draft.\n\nContinue the conversation from where it left off.";
    let mut summary_row = row("user", "summary-1", json!(summary));
    summary_row["isCompactSummary"] = json!(true);
    let events =
        project_transcript(json!([text_row("user", "turn-a", "hello"), text_row("assistant", "a1", "hi"), summary_row, text_row("user", "turn-b", "carry on")]));
    let markers = all_of(&events, "thread.state.changed");
    assert_eq!(markers.len(), 1, "one marker for one compaction");
    assert_eq!(markers[0]["payload"]["state"], "compacted");
    assert_eq!(markers[0]["payload"]["summary"], summary);
    assert_eq!(user_texts(&events), ["hello", "carry on"]);
    assert_eq!(markers[0]["raw"]["source"], HISTORICAL_RAW_SOURCE, "a replayed row is the past, and says so");
}

// A task notification is an update, not a user turn

/// "replays each notification as the task.completed row the live stream makes of it"
///
/// The row the CLI writes when a background task's end wakes the session: `type: "user"`, plain-string content, `origin.kind:
/// "task-notification"` (a field `getSessionMessages` does not pass on). Live, the same end arrives as a `system/task_notification` frame and
/// becomes a `task.completed` row; the frame is not in the transcript, so the row is all that is left of it.
#[test]
fn replays_each_notification_as_its_task_end() {
    let shell_done = "<task-notification>\n<task-id>bwrpi22v7</task-id>\n<tool-use-id>toolu_01WVNkMbr9atZ5NvvHWLUxRe</tool-use-id>\n<output-file>/tmp/claude/tasks/bwrpi22v7.output</output-file>\n<status>completed</status>\n<summary>Background command \"Run tests three times\" completed (exit code 0)</summary>\n</task-notification>";
    let agent_failed = "<task-notification>\n<task-id>a02af14dc14297acc</task-id>\n<status>failed</status>\n<summary>Agent \"Implement PlacementWorld\" failed</summary>\n<note>The user can send it another message.</note>\n</task-notification>";
    let events = project_transcript(json!([
        text_row("user", "turn-a", "run the tests"),
        text_row("assistant", "a1", "Started them."),
        row("user", "wake-1", json!(shell_done)),
        text_row("assistant", "a2", "They passed."),
        text_row("user", "wake-2", &format!("{agent_failed}\n{shell_done}"))
    ]));
    assert_eq!(user_texts(&events), ["run the tests"]);
    let completed = all_of(&events, "task.completed");
    let rows: Vec<_> = completed.iter().map(|event| (event["turnId"].as_str().unwrap(), event["payload"].clone())).collect();
    let shell = json!({
        "taskId": "bwrpi22v7",
        "status": "completed",
        "summary": "Background command \"Run tests three times\" completed (exit code 0)",
        "exitCode": 0
    });
    let agent = json!({ "taskId": "a02af14dc14297acc", "status": "failed", "summary": "Agent \"Implement PlacementWorld\" failed" });
    assert_eq!(rows, [("wake-1", shell.clone()), ("wake-2", agent), ("wake-2", shell)]);
    for event in completed {
        assert_eq!(event["raw"]["source"], HISTORICAL_RAW_SOURCE, "a replayed row is the past");
    }
}

// The CLI's own user rows

/// Rows the CLI writes as `type: "user"` that nobody typed in this shape, as found in real transcripts (`isMeta` rows never reach the projection:
/// `getSessionMessages` drops them).
fn cli_rows() -> Vec<Value> {
    project_transcript(json!([
        text_row("user", "turn-a", "fix the bug"),
        row("assistant", "a1", json!([{ "type": "tool_use", "id": "tu-1", "name": "Bash", "input": { "command": "make" } }])),
        row(
            "user",
            "r1",
            json!([
                { "type": "tool_result", "tool_use_id": "tu-1", "content": "interrupted", "is_error": true },
                { "type": "text", "text": "[Request interrupted by user for tool use]" }
            ])
        ),
        text_row("user", "turn-b", "try again"),
        text_row("assistant", "a2", "Retrying."),
        text_row("user", "stop-b", "[Request interrupted by user]"),
        row(
            "user",
            "turn-c",
            json!(
                "<command-name>/compact</command-name>\n            <command-message>compact</command-message>\n            <command-args></command-args>"
            )
        ),
        row("user", "out-c", json!("<local-command-stdout>Compacted </local-command-stdout>")),
        row(
            "user",
            "turn-d",
            json!(
                "<command-name>/review</command-name>\n<command-message>review</command-message>\n<command-args>the auth module</command-args>"
            )
        )
    ]))
}

/// "replays only what the user typed as user messages, a command as they typed it"
#[test]
fn replays_only_what_the_user_typed() {
    assert_eq!(user_texts(&cli_rows()), ["fix the bug", "try again", "/compact", "/review the auth module"]);
}

/// "settles a turn the user interrupted as interrupted, as the live turn was"
#[test]
fn settles_an_interrupted_turn() {
    let events = cli_rows();
    let completed = all_of(&events, "turn.completed");
    let states: Vec<_> = completed.iter().map(|event| [event["turnId"].as_str().unwrap(), event["payload"]["state"].as_str().unwrap()]).collect();
    assert_eq!(states, [["turn-a", "interrupted"], ["turn-b", "interrupted"], ["turn-c", "completed"], ["turn-d", "completed"]]);
}

// The host's own prompt after a restart

/// "replays the turn it opened without a user message, as live"
#[test]
fn replays_a_host_prompt_without_a_user_message() {
    let events = project_transcript(json!([
        text_row("user", "turn-a", "build it"),
        text_row("user", "turn-b", CONTINUATION_PROMPT),
        text_row("assistant", "a2", "Picking up the build.")
    ]));
    let completed = all_of(&events, "item.completed");
    let items: Vec<_> = completed.iter().map(|event| [event["turnId"].as_str().unwrap(), event["payload"]["itemType"].as_str().unwrap()]).collect();
    assert_eq!(items, [["turn-a", "user_message"], ["turn-b", "assistant_message"]]);
}

// Rows the TS suite does not cover

/// A list as a tool's input is summarised as written, not as an empty call.
#[test]
fn a_list_input_is_kept_and_summarised() {
    let events = project_turn(json!([{
        "role": "assistant",
        "content": [
            { "type": "tool_use", "id": "toolu_l", "name": "Lister", "input": ["a", 1] },
            { "type": "tool_use", "id": "toolu_b", "name": "Lister", "input": ["x".repeat(500)] },
            { "type": "tool_use", "id": "toolu_n", "name": "Lister", "input": "not an object" }
        ]
    }]));
    assert_eq!(item(&events, "toolu_l")["payload"]["detail"], r#"Lister: ["a",1]"#);
    assert_eq!(item(&events, "toolu_l")["payload"]["data"]["input"], json!(["a", 1]));
    assert_eq!(item(&events, "toolu_b")["payload"]["detail"], format!("Lister: [\"{}...", "x".repeat(395)));
    assert_eq!(item(&events, "toolu_n")["payload"]["detail"], "Lister: {}");
}

/// What the projection passes over: odd rows, odd blocks, a call without an id. None of them loses the rest of its turn.
#[test]
fn odd_rows_and_blocks_do_not_lose_the_turn() {
    let events = project_turn(json!([
        null, "text", 7, [], { "role": "system", "content": "no" }, { "type": "user", "message": null }, { "type": "user", "message": [] },
        {
            "type": "assistant",
            "message": {
                "role": "user",
                "model": 7,
                "content": [
                    null, "loose", ["text"], { "type": 3 }, { "type": "text" }, { "type": "text", "text": "\u{feff} \n" },
                    { "type": "tool_use", "name": "Bash" }, { "type": "tool_result", "content": "whose?" },
                    { "type": "tool_result", "tool_use_id": " toolu_o ", "content": [" two\n", { "type": "text", "text": "\tparts " }], "is_error": "yes" },
                    { "type": "redacted_thinking", "content": [{ "type": "text", "text": "hidden" }] },
                    { "type": "text", "text": "kept" }
                ]
            }
        }
    ]));
    let items: Vec<_> = all_of(&events, "item.completed")
        .iter()
        .map(|event| (event["payload"]["itemType"].as_str().unwrap(), event["payload"]["status"].as_str().unwrap(), event["payload"]["detail"].as_str().unwrap()))
        .collect();
    // The row's own type decides whose message it is, and a result whose call was not seen shows its text.
    assert_eq!(items, [("dynamic_tool_call", "completed", "two parts"), ("reasoning", "completed", "hidden"), ("assistant_message", "completed", "kept")]);
    assert_eq!(item(&events, "toolu_o")["payload"]["data"].get("toolName"), None);
    assert_eq!(all_of(&events, "turn.started")[0]["payload"], json!({}));
}

/// `detail` is one line of at most 400 UTF-16 units, the text itself stays whole.
#[test]
fn a_long_text_is_elided_in_its_detail_only() {
    let text = format!("a\n\n{}", "é".repeat(500));
    let events = project_turn(json!([{ "role": "assistant", "content": text }]));
    let row = items_of(&events, "assistant_message")[0];
    assert_eq!(row["payload"]["detail"], format!("a {}…", "é".repeat(397)));
    assert_eq!(row["payload"]["data"]["text"], text);
}
