//! Port of packages/api/src/agent-chat/session-tools.test.ts: every test that needs this module alone. The one that
//! goes through `slimActivityPayload` belongs to the crate that has `slim.rs`.
use super::*;
use serde_json::json;

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}
fn references(data: Value, keys: &[&str]) -> Option<Value> {
    session_tool_references(&map(data), keys).map(Value::Object)
}
fn project(data: Value, keys: &[&str]) -> Option<Value> {
    project_session_tool_data(&map(data), keys).map(|row| rt::json::to_value(&row))
}
fn names(list: &[&str]) -> IndexSet<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}
/// `text.padEnd(length, fill)`.
fn pad(text: &str, length: usize, fill: &str) -> String {
    rt::str16::pad_end(text, length, fill)
}

/// every provider's spelling parses to the bare name
#[test]
fn every_spelling_parses_to_the_bare_name() {
    assert_eq!(parse_session_tool_name("mcp__orquester__html_render"), Some("html_render"));
    assert_eq!(parse_session_tool_name("orquester__thread_wait"), Some("thread_wait"));
    assert_eq!(parse_session_tool_name("orquester.task_status"), Some("task_status"));
    assert_eq!(parse_session_tool_name("orquester-0123456789abcdef_echo"), Some("echo"));
}

/// anything else is not a session tool
#[test]
fn anything_else_is_not_a_session_tool() {
    for name in [
        "mcp__github__create_issue",
        "orquester",
        "mcp__orquester__",
        "mcp__orquester__Upper",
        "orquester-0123_echo", // a short key is not OpenCode's server
        "orquester-0123456789ABCDEF_echo",
        "xorquester__echo",
    ] {
        assert_eq!(parse_session_tool_name(name), None, "{name}");
    }
    // TS passes `undefined` and `7`: the callers' `as_str()` refuses what is no string.
    assert_eq!(session_tool_name_from_provider_data(&json!({ "toolName": 7 })), None);
    assert_eq!(session_tool_name_from_provider_data(&json!({})), None);
    assert!(is_session_tools_server_name("orquester"));
    assert!(is_session_tools_server_name("orquester-0123456789abcdef"));
    assert!(!is_session_tools_server_name("orquester-x"));
}

/// the provider spelling is read off each provider's activity data
#[test]
fn provider_spelling_is_read_off_activity_data() {
    for (data, expected, why) in [
        (json!({ "toolName": "mcp__orquester__echo", "input": {} }), Some("echo"), "Claude"),
        (json!({ "server": "orquester", "tool": "echo", "arguments": {} }), Some("echo"), "Codex"),
        (json!({ "toolUseId": "c1", "vendorTool": "orquester__echo" }), Some("echo"), "Grok"),
        (json!({ "vendorTool": "use_tool", "rawInput": { "tool_name": "orquester__echo", "tool_input": {} } }), Some("echo"), "Grok's use_tool meta-tool: the qualified key is its argument"),
        (json!({ "rawInput": { "variant": "UseTool", "tool_name": "orquester__echo" } }), None, "arguments alone are no use_tool call: the adapter's vendorTool says so"),
        (json!({ "vendorTool": "use_tool", "rawInput": { "tool_name": "serena__echo" } }), None, "another server through use_tool"),
        (json!({ "vendorTool": "read_file", "rawInput": { "tool_name": "orquester__echo" } }), None, "a tool_name argument of any other tool names nothing"),
        (json!({ "tool": "orquester-0123456789abcdef_echo", "toolUseId": "c" }), Some("echo"), "OpenCode"),
        (json!({ "server": "github", "tool": "echo" }), None, "another server's call"),
        (json!({ "server": "github", "tool": "orquester__echo" }), None, "another server's call, its tool spelled like ours"),
        (Value::Null, None, "null"),
    ] {
        assert_eq!(session_tool_name_from_provider_data(&data), expected, "{why}");
    }
}

/// a row is a session tool's only by the ingestion's marker, never by its spelling
#[test]
fn only_the_marker_makes_a_row_a_session_tools() {
    let registered = names(&["echo"]);
    // The host's own tool: marked.
    let data = json!({ "toolName": "mcp__orquester__echo", "input": {} });
    let marked = session_tool_marked_data(&data, &registered);
    assert_eq!(*marked, json!({ "toolName": "mcp__orquester__echo", "input": {}, "sessionTool": { "name": "echo" } }));
    assert_eq!(session_tool_name_of_data(&marked), Some("echo"));
    // A user's same-named external /mcp server: spelled alike, never marked, never read as ours.
    let external = json!({ "toolName": "mcp__orquester__send_message", "input": {} });
    assert_eq!(*session_tool_marked_data(&external, &registered), json!({ "toolName": "mcp__orquester__send_message", "input": {} }));
    assert_eq!(session_tool_name_of_data(&external), None);
    assert_eq!(session_tool_name_of_data(&json!({ "toolName": "mcp__orquester__echo" })), None, "spelling alone is not provenance");
    // No session tools: nothing marked.
    let plain = json!({ "server": "orquester", "tool": "echo" });
    assert_eq!(*session_tool_marked_data(&plain, &names(&[])), json!({ "server": "orquester", "tool": "echo" }));
}

/// reference fields are read from structuredContent or the JSON text block
#[test]
fn references_come_from_structured_content_or_the_text_block() {
    let reference = json!({ "attachmentId": "a1", "title": "Chart", "height": 400 });
    let keys = ["htmlRender"];
    let kept = Some(json!({ "htmlRender": reference }));
    let text = rt::json::stringify(&json!({ "htmlRender": reference }));
    let json = rt::json::stringify(&json!({ "htmlRender": reference, "message": "m" }));
    for (data, expected, why) in [
        (json!({ "server": "orquester", "tool": "x", "result": { "content": [], "structuredContent": { "htmlRender": reference, "message": "m" } } }), kept.clone(), "Codex: a CallToolResult with structuredContent"),
        (json!({ "toolName": "mcp__orquester__x", "result": { "type": "tool_result", "content": [{ "type": "text", "text": text }] } }), kept.clone(), "Claude: the tool_result block carries the JSON as text only"),
        (json!({ "tool": "orquester-0123456789abcdef_x", "result": text }), kept.clone(), "OpenCode: the output is the text itself"),
        // Grok's use_tool: `OkayOutput` joins the text blocks and the structuredContent (as JSON) one per line.
        (json!({ "rawOutput": { "type": "MCP", "server_name": "orquester", "output": { "OkayOutput": format!("{json}\n{json}") } } }), kept.clone(), "Grok: fixture 32"),
        (json!({ "rawOutput": { "type": "MCP", "output": { "OkayOutput": json } } }), kept.clone(), "Grok: fixture 33, one line"),
        (json!({ "rawOutput": { "type": "MCP", "output": { "OkayOutput": format!("Published.\n{json}") } } }), kept.clone(), "Grok: a text line before it"),
        (json!({ "rawOutput": { "output": { "OkayOutput": "{\"htmlRender\":1}\n{not json\n{\"other\":2}" } } }), Some(json!({ "htmlRender": 1 })), "the last line carrying a listed key wins; no JSON object is skipped"),
        (json!({ "result": { "structuredContent": { "other": 1 } } }), None, "a key nobody listed is not kept"),
        (json!({ "result": { "structuredContent": { "htmlRender": { "blob": "x".repeat(SESSION_TOOL_REFERENCE_MAX_BYTES) } } } }), None, "an oversized reference is dropped whole"),
        (json!({ "result": "plain text" }), None, "not JSON"),
    ] {
        assert_eq!(references(data, &keys), expected, "{why}");
    }
    assert_eq!(references(json!({ "result": { "structuredContent": { "htmlRender": reference } } }), &[]), None);
}

/// projectSessionToolData keeps the marker and adds its references
#[test]
fn project_keeps_the_marker_and_adds_references() {
    assert_eq!(project(json!({ "server": "orquester", "tool": "echo", "sessionTool": { "name": "echo" } }), &["x"]), Some(json!({ "name": "echo" })));
    assert_eq!(
        project(json!({ "server": "orquester", "tool": "echo", "sessionTool": { "name": "echo" }, "result": { "structuredContent": { "x": 1 } } }), &["x"]),
        Some(json!({ "name": "echo", "references": { "x": 1 } }))
    );
    assert_eq!(project(json!({ "server": "orquester", "tool": "echo" }), &["x"]), None, "unmarked");
}

/// a desktop action's desktopRef survives slimming, so its chat row links the desktop after a reload
#[test]
fn desktop_ref_survives_slimming() {
    let desktop_ref = json!({ "desktopId": "d1", "projectPath": "/w/p", "screenshotId": "s1", "action": "click", "summary": "Clicked at 412, 300" });
    let data = json!({ "server": "orquester", "tool": "desktop_action", "sessionTool": { "name": "desktop_action" }, "result": { "structuredContent": { "desktopRef": desktop_ref, "seq": 4 } } });
    assert_eq!(project(data, SESSION_TOOL_REFERENCE_KEYS), Some(json!({ "name": "desktop_action", "references": { "desktopRef": desktop_ref } })));
}

/// a row slimmed before keeps its references: the summary its result became is not re-read
#[test]
fn a_row_slimmed_before_keeps_its_references() {
    let reference = json!({ "attachmentId": "t1-0f8fad5b-d9cb-469f-a165-70867728950e-html", "title": "Chart", "height": 400 });
    let slimmed_once = json!({
        "server": "orquester",
        "tool": "html_render",
        "result": "{\"htmlRender\":{\"attachmentId\":\"t1-0f8fad5b-d9cb-469f-a165-7086…",
        "sessionTool": { "name": "html_render", "references": { "htmlRender": reference } }
    });
    assert_eq!(project(slimmed_once.clone(), SESSION_TOOL_REFERENCE_KEYS), Some(json!({ "name": "html_render", "references": { "htmlRender": reference } })));
    // Only the listed keys, and still under the size cap.
    let mut other = slimmed_once;
    other["sessionTool"] = json!({ "name": "html_render", "references": { "other": 1 } });
    assert_eq!(project_session_tool_data(&map(other), SESSION_TOOL_REFERENCE_KEYS).unwrap().references, None);
}

/// image bytes leave every provider's recorded result; the rest stays
#[test]
fn image_bytes_leave_every_providers_result() {
    let png = pad("iVBORw0KGgo", 400_000, "A");
    let preview = json!({ "width": 728, "contentHeight": 300, "capturedHeight": 300, "consoleMessages": [] });
    let preview_json = rt::json::stringify(&preview);
    for (provider, mut data) in [
        // The MCP CallToolResult as the server answered it.
        (
            "codex",
            json!({
                "server": "orquester",
                "tool": "html_preview",
                "arguments": { "html": "<p>x</p>" },
                "result": { "content": [{ "type": "image", "data": png, "mimeType": "image/png" }, { "type": "text", "text": preview_json }], "structuredContent": preview }
            }),
        ),
        // The CLI's tool_result block, the image as a base64 source.
        (
            "claude",
            json!({
                "toolName": "mcp__orquester__html_preview",
                "input": { "html": "<p>x</p>" },
                "result": {
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "content": [{ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": png } }, { "type": "text", "text": preview_json }]
                }
            }),
        ),
        // Images become data-URL attachments on the part's state.
        (
            "opencode",
            json!({
                "tool": "orquester-0123456789abcdef_html_preview",
                "state": {
                    "status": "completed",
                    "input": { "html": "<p>x</p>" },
                    "output": preview_json,
                    "attachments": [{ "type": "file", "mime": "image/png", "url": format!("data:image/png;base64,{png}") }]
                },
                "result": preview_json
            }),
        ),
        // ACP content blocks.
        (
            "grok",
            json!({
                "vendorTool": "use_tool",
                "rawInput": { "tool_name": "orquester__html_preview", "tool_input": { "html": "<p>x</p>" } },
                "content": [{ "type": "content", "content": { "type": "image", "data": png, "mimeType": "image/png" } }],
                "rawOutput": { "type": "MCP", "tool_name": "html_preview", "server_name": "orquester", "output": { "OkayOutput": preview_json } }
            }),
        ),
    ] {
        data["sessionTool"] = json!({ "name": "html_preview" });
        let bounded = bound_session_tool_data(&data);
        let json = rt::json::stringify(&*bounded);
        assert!(!json.contains(&png[..2000]), "{provider}: no image bytes");
        assert!(rt::str16::len(&json) < 4_000, "{provider}: {} bytes", json.len());
        assert!(json.contains("omitted"), "{provider}");
        assert!(json.contains(r#"\"contentHeight\":300"#) || json.contains(r#""contentHeight":300"#), "{provider}");
        assert_eq!(bounded["sessionTool"], json!({ "name": "html_preview" }));
    }
}

/// An image block keeps its other fields, in place, beside the count of what left.
#[test]
fn image_blocks_say_what_was_omitted() {
    let bounded = |value: Value| rt::json::stringify(&*bound_session_tool_data(&value));
    assert_eq!(bounded(json!({ "type": "image", "data": "QUJDRA==", "mimeType": "image/png" })), r#"{"type":"image","mimeType":"image/png","omittedBytes":6}"#);
    assert_eq!(
        bounded(json!([{ "type": "image", "source": { "type": "base64", "data": "QUJD", "media_type": "image/png" }, "id": 1 }])),
        r#"[{"type":"image","source":{"type":"base64","media_type":"image/png","omittedBytes":3},"id":1}]"#
    );
    let url = |head: &str| Value::String(format!("data:{head}{}", "é ".repeat(600)));
    assert_eq!(bounded(url("text/plain,")), r#""[text/plain omitted: 900 bytes]""#);
    assert_eq!(bounded(url("")), r#""[data omitted: 903 bytes]""#);
    assert_eq!(bounded(url(&format!("{},", "x".repeat(195)))), r#""[data omitted: 900 bytes]""#);
}

/// a string blob is cut at the cap; arguments and small values stay intact
#[test]
fn a_string_blob_is_cut_at_the_cap() {
    let big = "word ".repeat((SESSION_TOOL_PERSISTED_STRING_MAX_BYTES + 5_000) / 5);
    let data = json!({
        "toolName": "mcp__orquester__echo",
        "input": { "html": big },
        "result": { "type": "tool_result", "content": big },
        "sessionTool": { "name": "echo" }
    });
    let bounded = bound_session_tool_data(&data);
    assert_eq!(bounded["input"], json!({ "html": big }), "the agent's arguments are kept as written");
    let content = bounded["result"]["content"].as_str().unwrap();
    assert!(rt::str16::len(content) < SESSION_TOOL_PERSISTED_STRING_MAX_BYTES + 100);
    assert!(rt::re!(r"… \[\d+ bytes omitted\]$").test(content));
    // Multi-byte text is cut on a whole character.
    let wide = json!({ "result": "é".repeat(SESSION_TOOL_PERSISTED_STRING_MAX_BYTES) });
    assert!(rt::re!(r"^é+… \[\d+ bytes omitted\]$").test(bound_session_tool_data(&wide)["result"].as_str().unwrap()));
    // Also where the cut splits one.
    let split = bound_session_tool_data(&json!(format!("x{}", "é".repeat(SESSION_TOOL_PERSISTED_STRING_MAX_BYTES)))).into_owned();
    assert_eq!(split, json!(format!("x{}… [65538 bytes omitted]", "é".repeat(32767))));
    let small = json!({ "toolName": "mcp__orquester__echo", "result": { "content": [{ "type": "text", "text": "{}" }] }, "sessionTool": { "name": "echo" } });
    assert!(matches!(bound_session_tool_data(&small), Cow::Borrowed(same) if *same == small));
}

/// a base64 run spelled into text is dropped whole, and the text around it stays
#[test]
fn a_base64_run_in_text_is_dropped_whole() {
    let blob = pad("iVBORw0KGgo", 300_000, "Ab9+/");
    let json = rt::json::stringify(&json!({ "width": 728, "contentHeight": 300 }));
    let short = "QUJD".repeat(100);
    let data = json!({ "rawOutput": { "output": { "OkayOutput": format!("{blob}\n{json}") } }, "result": blob, "short": short });
    let bounded = bound_session_tool_data(&data);
    assert_eq!(bounded["rawOutput"]["output"]["OkayOutput"], json!(format!("[base64 omitted: 225000 bytes]\n{json}")));
    assert_eq!(bounded["result"], json!("[base64 omitted: 225000 bytes]"));
    assert_eq!(bounded["short"], json!(short), "a run below the threshold is kept");
}

/// base64 runs: exactly the threshold is dropped, one short is kept, padding and base64url included
#[test]
fn base64_runs_at_the_threshold() {
    let n = SESSION_TOOL_BASE64_RUN_MIN_CHARS;
    let kept = format!("x {} y", "A".repeat(n - 1));
    assert_eq!(drop_base64_runs(&kept), kept);
    assert_eq!(drop_base64_runs(&"A".repeat(n)), format!("[base64 omitted: {} bytes]", n * 3 / 4));
    // Up to two "=" belong to the run; a third stays.
    assert_eq!(drop_base64_runs(&format!("{}===!", "A".repeat(n))), format!("[base64 omitted: {} bytes]=!", (n + 2) * 3 / 4));
    // base64url, at the start, the end, and twice in one string.
    let url = "-_".repeat(n / 2);
    assert_eq!(drop_base64_runs(&format!("{url} mid {}", "Z".repeat(n))), format!("[base64 omitted: {0} bytes] mid [base64 omitted: {0} bytes]", n * 3 / 4));
    let plain = "word ".repeat(2000);
    assert_eq!(drop_base64_runs(&plain), plain);
}

/// base64 runs: adversarial input — many runs one short of the threshold — is one linear pass
#[test]
fn adversarial_base64_runs_are_one_linear_pass() {
    // 4 MiB of runs 4095 long: rescanning each run from every start would take thousands of passes.
    let near_miss = format!("{} ", "A".repeat(SESSION_TOOL_BASE64_RUN_MIN_CHARS - 1));
    let adversarial = near_miss.repeat((4 * 1024 * 1024usize).div_ceil(near_miss.len()));
    // Twice that of droppable runs is the CPU baseline; this thread's CPU excludes other tests and scheduling pauses.
    let cpu = || std::time::Duration::from(nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID).unwrap());
    let baseline_run = format!("{} ", "B".repeat(SESSION_TOOL_BASE64_RUN_MIN_CHARS));
    let baseline_input = baseline_run.repeat((2 * adversarial.len()).div_ceil(baseline_run.len()));
    let started = cpu();
    drop_base64_runs(&baseline_input);
    let baseline = cpu() - started;
    let started = cpu();
    assert!(drop_base64_runs(&adversarial) == adversarial);
    // The same size again with every other run long enough: all of those go.
    let mixed = format!("{near_miss}{baseline_run}").repeat(500);
    let out = drop_base64_runs(&mixed);
    assert_eq!(out.matches("[base64 omitted:").count(), 500);
    assert!(!out.contains('B'));
    let used = cpu() - started;
    assert!(used < 16 * baseline, "near-miss runs stay within the same-size CPU baseline: {used:?} for {baseline:?}");
}

/// Codex's alternate name for our server is ours; a row its adapter says is another server's never is
#[test]
fn codex_alternate_name_is_ours() {
    let registered = names(&["echo"]);
    assert!(is_session_tools_server_name("orquester_session"));
    assert!(is_session_tools_server_name("orquester_session_2"));
    assert!(!is_session_tools_server_name("orquester_sessions"));
    let marked = json!({ "server": "orquester_session", "tool": "echo", "sessionToolsServer": true });
    assert_eq!(session_tool_marked_data(&marked, &registered)["sessionTool"], json!({ "name": "echo" }));
    // A user's own `orquester` in a chat where ours is `orquester_session`: same spelling, not ours.
    let other = json!({ "server": "orquester", "tool": "echo", "sessionToolsServer": false });
    assert!(session_tool_marked_data(&other, &registered).get("sessionTool").is_none());
}
