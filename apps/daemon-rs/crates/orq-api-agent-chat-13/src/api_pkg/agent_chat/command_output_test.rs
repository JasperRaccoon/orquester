//! Port of packages/api/src/agent-chat/command-output.test.ts
//!
//! The rule the GUI's timeline and the MCP's transcript share: the output locations and their order, and when a `detail` is an
//! echo of the command.
use super::*;
use orq_api_agent_chat_8::api_pkg::agent_chat::slim::slim_activity_payload;
use serde_json::json;

/// `{ itemType: "command_execution", ...fields }`.
fn command(fields: Value) -> Value {
    let mut payload = json!({"itemType": "command_execution"});
    json::spread(payload.as_object_mut().unwrap(), &fields);
    payload
}

/// `{ ...base, ...fields }`.
fn with(base: &Value, fields: Value) -> Value {
    let mut next = base.clone();
    json::spread(next.as_object_mut().unwrap(), &fields);
    next
}

/// `commandDisplayDetail(payload)`.
fn shown(payload: Value) -> Option<String> {
    command_display_detail(&payload, None)
}

/// `commandDisplayDetail(payload, { detail })`.
fn shown_keeping(payload: &Value, detail: Option<&str>) -> Option<String> {
    command_display_detail(payload, Some(CommandDisplayDetailOptions { detail }))
}

fn text(data: Value) -> Option<String> {
    command_output_text(Some(&data))
}

fn some(text: &str) -> Option<String> {
    Some(text.to_owned())
}

fn stored(text: &str, whole: bool) -> Option<StoredCommandOutput> {
    Some(StoredCommandOutput { text: text.to_owned(), whole })
}

/// a detail that repeats the row's title gives way to the output
#[test]
fn a_detail_that_repeats_the_title_gives_way_to_the_output() {
    let payload = command(json!({"title": "pnpm test", "detail": "pnpm test", "data": {"item": {"aggregatedOutput": "2 passed\n"}}}));
    assert_eq!(shown(payload), some("2 passed"));
    // With no output to show instead, the detail stands.
    assert_eq!(shown(command(json!({"title": "pnpm test", "detail": "pnpm test"}))), some("pnpm test"));
}

/// Grok: an executing call whose detail echoes the command shows rawOutput's stdout and stderr, joined
#[test]
fn grok_an_executing_echo_shows_raw_output_joined() {
    let payload = command(json!({
        "title": "Execute `echo hi`",
        "detail": "echo hi",
        "data": {"kind": "execute", "command": "echo hi", "rawOutput": {"stdout": "hi\n", "stderr": "  warning: slow\n"}}
    }));
    assert_eq!(shown(payload), some("hi\nwarning: slow"));
    let stderr_only = command(json!({
        "detail": "false",
        "data": {"kind": "execute", "command": "false", "rawOutput": {"stdout": "  ", "stderr": "exit 1"}}
    }));
    assert_eq!(shown(stderr_only), some("exit 1"));
}

/// an echo with no output yet shows no detail at all: the row already shows the command
#[test]
fn an_echo_with_no_output_yet_shows_no_detail() {
    assert_eq!(shown(command(json!({"detail": "echo hi", "data": {"kind": "execute", "command": "echo hi"}}))), None);
    // A top-level command counts the same as the data's.
    assert_eq!(shown(command(json!({"detail": "echo hi", "command": "echo hi", "data": {"kind": "execute"}}))), None);
    // Blank output is no output.
    let blank = json!({"detail": "echo hi", "data": {"kind": "execute", "command": "echo hi", "rawOutput": {"stdout": " \n"}}});
    assert_eq!(shown(command(blank)), None);
}

/// an echo cut short with "..." or "…" is still an echo, and cannot mask the output
#[test]
fn an_echo_cut_short_is_still_an_echo() {
    let long_command = format!("echo {}", "x".repeat(200));
    let data = json!({"kind": "execute", "command": long_command});
    for cut in [format!("{}...", &long_command[..177]), format!("{}…", &long_command[..80])] {
        let printed = with(&data, json!({"rawOutput": {"content": "done"}}));
        assert_eq!(shown(command(json!({"detail": cut, "data": printed}))), some("done"));
        assert_eq!(shown(command(json!({"detail": cut, "data": data}))), None);
    }
    // A cut that is not a head of the command is not an echo; nor is a bare ellipsis.
    assert_eq!(shown(command(json!({"detail": "rm -rf …", "data": data}))), some("rm -rf …"));
    assert_eq!(shown(command(json!({"detail": "...", "data": data}))), some("..."));
}

/// an echo counts only on a call whose data says it executes (ACP's kind, any case)
#[test]
fn an_echo_counts_only_on_an_executing_call() {
    let data = json!({"command": "ls", "rawOutput": {"content": "a.ts"}});
    // With no kind (Claude's data carries none), a detail equal to the command stands.
    assert_eq!(shown(command(json!({"detail": "ls", "data": data}))), some("ls"));
    assert_eq!(shown(command(json!({"detail": "ls", "data": with(&data, json!({"kind": " EXECUTE "}))}))), some("a.ts"));
    assert_eq!(shown(command(json!({"detail": "ls", "data": with(&data, json!({"kind": "read"}))}))), some("ls"));
}

/// a provider detail that already says more stands (OpenCode's output, Codex's own detail)
#[test]
fn a_detail_that_already_says_more_stands() {
    let open_code = command(json!({"detail": "first line\nsecond line", "data": {"command": "cat file", "result": "first line"}}));
    assert_eq!(shown(open_code), some("first line\nsecond line"));
    assert_eq!(shown(command(json!({"detail": "  2 passed  ", "data": {"command": "pnpm test"}}))), some("2 passed"));
}

/// any other row shows its own detail, trimmed, whatever output its data carries
#[test]
fn any_other_row_shows_its_own_detail() {
    let patch = json!({"itemType": "file_change", "title": "Edit", "detail": "  3 lines ", "data": {"rawOutput": {"content": "x"}}});
    assert_eq!(shown(patch), some("3 lines"));
    assert_eq!(shown(json!({"itemType": "mcp_tool_call", "data": {"result": "r"}})), None);
    // TS also passes `undefined`, which a payload cannot be here.
    for payload in [json!(null), json!("text"), json!(7), json!(["detail"])] {
        assert_eq!(shown(payload), None);
    }
}

/// options.detail is the detail the caller kept: none reads as an empty one
#[test]
fn options_detail_is_the_detail_the_caller_kept() {
    let payload = command(json!({"title": "t", "detail": "the label", "data": {"rawOutput": {"content": "out"}}}));
    assert_eq!(shown(payload.clone()), some("the label"));
    assert_eq!(shown_keeping(&payload, None), some("out"));
    assert_eq!(shown_keeping(&json!({"detail": "the label"}), None), None);
    assert_eq!(shown_keeping(&json!({"detail": "ignored"}), Some("kept")), some("kept"));
}

/// Codex aggregated output remains readable after wire projection
#[test]
fn codex_aggregated_output_remains_readable_after_slimming() {
    let payload = command(json!({
        "title": "Bash",
        "data": {"item": {"command": "pnpm test", "aggregatedOutput": "\n> pnpm test\n2 passed\n"}}
    }));
    assert_eq!(command_display_detail(&slim_activity_payload(&payload), None), some("> pnpm test"));
}

// command_output_text: the WHOLE output (the MCP's read_tool_output), read from the places the preview reads, in its order.

/// commandOutputText: Codex's aggregatedOutput whole — every line and its whitespace — where the preview trims it
#[test]
fn command_output_text_keeps_aggregated_output_whole() {
    let data = json!({"item": {"command": "pnpm test", "aggregatedOutput": "\n> pnpm test\n\n  2 passed\n"}});
    assert_eq!(text(data.clone()), some("\n> pnpm test\n\n  2 passed\n"));
    assert_eq!(shown(command(json!({"data": data}))), some("> pnpm test\n\n  2 passed"));
}

/// commandOutputText: rawOutput's stdout then its stderr, each starting a line of its own; a blank stream is no output
#[test]
fn command_output_text_joins_stdout_and_stderr() {
    let streams = |stdout: &str, stderr: &str| json!({"rawOutput": {"stdout": stdout, "stderr": stderr}});
    assert_eq!(text(streams("hi\n", "  warning: slow\n")), some("hi\n  warning: slow\n"));
    assert_eq!(text(streams("no newline", "err")), some("no newline\nerr"));
    assert_eq!(text(streams(" \n", "exit 1")), some("exit 1"));
    assert_eq!(text(streams("only stdout\n", "")), some("only stdout\n"));
    // The preview of the same data: each stream trimmed, joined by a newline (unchanged).
    assert_eq!(shown(command(json!({"data": streams("hi\n", "  warning: slow\n")}))), some("hi\nwarning: slow"));
}

/// commandOutputText: ACP content blocks' texts, each starting a line of its own — only `content` blocks, blank ones skipped
#[test]
fn command_output_text_joins_acp_content_blocks() {
    let data = json!({
        "kind": "execute",
        "content": [
            {"type": "content", "content": {"type": "text", "text": "hi from ACP\n"}},
            {"type": "diff", "path": "a.ts", "oldText": "", "newText": "x"},
            {"type": "content", "content": {"type": "text", "text": "   "}},
            {"type": "content", "content": {"type": "text", "text": " second block "}},
            {"type": "content", "content": {"type": "text", "text": "third"}}
        ]
    });
    assert_eq!(text(data.clone()), some("hi from ACP\n second block \nthird"));
    assert_eq!(shown(command(json!({"detail": "", "data": data}))), some("hi from ACP\nsecond block\nthird"));
}

/// commandOutputText reads the places in the preview's order: the same place wins, as the provider wrote it
#[test]
fn command_output_text_reads_the_places_in_the_previews_order() {
    // Each place padded with whitespace: the whole output keeps it, the preview trims it: the SAME place either way.
    let places = [
        ("aggregatedOutput", json!({"item": {"aggregatedOutput": " aggregatedOutput\n", "result": {"content": "item result"}}})),
        ("item result", json!({"item": {"result": {"content": " item result\n"}}, "rawOutput": "raw text"})),
        ("raw text", json!({"rawOutput": " raw text\n"})),
        ("raw content", json!({"rawOutput": {"content": " raw content\n", "stdout": "stdout"}})),
        ("stdout", json!({"rawOutput": {"stdout": " stdout\n", "output": "output"}})),
        ("output", json!({"rawOutput": {"output": " output\n", "output_for_prompt": "for prompt"}})),
        (
            "for prompt",
            json!({"rawOutput": {"output_for_prompt": " for prompt\n"}, "content": [{"type": "content", "content": {"text": "acp"}}]}),
        ),
        ("acp", json!({"content": [{"type": "content", "content": {"text": " acp\n"}}], "result": {"content": "result content"}})),
        ("result content", json!({"result": {"content": " result content\n"}})),
        ("result text", json!({"result": " result text\n"})),
    ];
    for (expected, data) in places {
        assert_eq!(text(data.clone()), Some(format!(" {expected}\n")), "{expected}");
        assert_eq!(shown(command(json!({"data": data}))), some(expected), "{expected}");
    }
    // Grok's real rawOutput (fixture grok/03b): its `output` is a byte array, never text, so output_for_prompt is read.
    let grok = json!({
        "kind": "execute",
        "rawOutput": {"type": "Bash", "output": [104, 105, 10], "output_for_prompt": "exit: 0\nhi\n", "exit_code": 0},
        "content": [{"type": "content", "content": {"type": "text", "text": "hi\n"}}]
    });
    assert_eq!(text(grok.clone()), some("exit: 0\nhi\n"));
    // The whole output is the UNSLIMMED item's first place. The wire's preview reads the slimmed data, whose rebuild keeps only
    // the ACP blocks' summary (as rawOutput.content): a different place, so a different text.
    let row = command(json!({"detail": "echo hi", "data": grok}));
    assert_eq!(command_output_text(slim_activity_payload(&row).get("data")), some("hi"));
}

/// commandOutputText: no output is undefined — no data, blanks, non-text values
#[test]
fn command_output_text_of_no_output_is_none() {
    assert_eq!(command_output_text(None), None);
    for data in [
        json!(null),
        json!("text"),
        json!(7),
        json!(["a"]),
        json!({}),
        json!({"item": {"aggregatedOutput": "  \n"}}),
        json!({"rawOutput": {"output": [104, 105]}}),
        json!({"rawOutput": {"stdout": " ", "stderr": "\n"}}),
        json!({"content": [{"type": "diff", "path": "a.ts"}]}),
        json!({"result": {"content": [{"type": "text", "text": "blocks"}]}}),
    ] {
        assert_eq!(command_output_text(Some(&data)), None, "{data}");
    }
}

/// storedCommandOutput: an item stored whole holds its output whole, whatever row of the call it is
#[test]
fn stored_command_output_of_a_whole_item_is_whole() {
    let output = "PASS a.test.ts\n  ✓ adds\n";
    let payload = command(json!({
        "status": "completed",
        "data": {"command": "pnpm test", "cwd": "/w/p", "item": {"aggregatedOutput": output}}
    }));
    for kind in ["tool.completed", "tool.updated", "tool.started"] {
        assert_eq!(stored_command_output(kind, &payload), stored(output, true), "{kind}");
    }
}

/// storedCommandOutput: a completion stored cut holds its output's head — Codex past 64 KiB — never the whole
#[test]
fn stored_command_output_of_a_cut_completion_is_a_part() {
    // As the Codex adapter stores a command whose output passed its bound (`bound_command_output`): the head, marked cut.
    let head = "ok\n".repeat(20);
    let cut = command(json!({
        "status": "completed",
        "truncated": true,
        "data": {"command": "cat big.log", "item": {"aggregatedOutput": head}}
    }));
    assert_eq!(stored_command_output("tool.completed", &cut), stored(&head, false));
}

/// storedCommandOutput: an update stored cut holds no part of the output — its data is the wire's one-line preview
#[test]
fn stored_command_output_of_a_cut_update_is_none() {
    // Ingestion persists every tool.updated already slimmed (§5.6): what `GET …/items/:itemId` serves back.
    let lines: String = (0..50).map(|i| format!("test {i} passed\n")).collect();
    let row = command(json!({"status": "inProgress", "data": {"item": {"command": "pnpm test", "aggregatedOutput": lines}}}));
    let slimmed = slim_activity_payload(&row);
    assert_eq!(slimmed.get("truncated"), Some(&json!(true)));
    assert_eq!(stored_command_output("tool.updated", &slimmed), None);
}

/// storedCommandOutput: no command, or no output, is nothing
#[test]
fn stored_command_output_without_a_command_or_an_output_is_none() {
    for payload in [
        json!({"itemType": "file_change", "data": {"item": {"aggregatedOutput": "x"}}}),
        command(json!({"data": {"command": "true", "exitCode": 0}})),
        command(json!({"truncated": true, "data": {}})),
        json!("a string payload"),
        json!(null),
    ] {
        assert_eq!(stored_command_output("tool.completed", &payload), None, "{payload}");
    }
}
