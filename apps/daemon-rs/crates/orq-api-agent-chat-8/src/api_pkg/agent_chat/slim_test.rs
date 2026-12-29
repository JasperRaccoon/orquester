//! Port of packages/api/src/agent-chat/slim.test.ts. Cases derived from T3 Code (MIT):
//! `apps/server/src/orchestration/ActivityPayloadProjection.ts`.
use super::*;
use crate::api_pkg::agent_chat::chat_images::image_tool_reference_of_activity_payload;
use orq_api_agent_chat_1::api_pkg::agent_chat::goal::parse_goal_updated_payload;
use serde_json::json;

fn slim(payload: Value) -> Value {
    slim_activity_payload(&payload).into_owned()
}

/// a non-record payload passes through
#[test]
fn a_non_record_payload_passes_through() {
    for payload in [json!("hello"), json!(null), json!(7)] {
        assert!(matches!(slim_activity_payload(&payload), Cow::Borrowed(same) if same == &payload));
    }
}

/// wire command output keeps the first meaningful line, elided at 84
#[test]
fn command_output_keeps_the_first_meaningful_line() {
    for (output, expected) in [
        ("   \n\n  first line  \nsecond".to_owned(), "first line".to_owned()),
        ("x".repeat(200), format!("{}…", "x".repeat(83))),
        (format!("{}🙂 more text", "x".repeat(82)), format!("{}…", "x".repeat(82))),
    ] {
        assert_eq!(slim(json!({ "data": { "rawOutput": output } }))["data"]["rawOutput"], json!({ "content": expected }));
    }
}

/// tool output is summarised and the row is flagged truncated
#[test]
fn tool_output_is_summarised_and_flagged() {
    let slim = slim(json!({
        "itemType": "command_execution",
        "status": "completed",
        "data": { "command": "pnpm test", "rawOutput": { "stdout": format!("line one\n{}", "noise\n".repeat(500)) } }
    }));
    assert_eq!(slim["truncated"], json!(true));
    assert_eq!(slim["data"]["command"], json!("pnpm test"));
    assert_eq!(slim["data"]["rawOutput"], json!({ "content": "line one" }));
}

/// an MCP tool call keeps only the allow-listed item fields
#[test]
fn an_mcp_call_keeps_only_the_listed_fields() {
    let slim = slim(json!({
        "itemType": "mcp_tool_call",
        "status": "completed",
        "data": {
            "toolCallId": "call-1",
            "item": {
                "type": "mcp_tool_call", "id": "i1", "tool": "search", "server": "docs", "status": "completed",
                "arguments": { "q": "x" }, "appContext": null, "error": null, "durationMs": 12,
                "result": { "content": [{ "type": "text", "text": "first hit\nsecond hit" }] },
                "secretInternalBlob": "x".repeat(50_000)
            }
        }
    }));
    assert_eq!(
        slim["data"]["item"],
        json!({
            "type": "mcp_tool_call", "id": "i1", "tool": "search", "server": "docs", "status": "completed",
            "arguments": { "q": "x" }, "appContext": null, "error": null, "durationMs": 12,
            "result": { "content": "first hit" }
        })
    );
    assert_eq!(slim["truncated"], json!(true));
}

/// changed files are promoted to a bounded top-level path list
#[test]
fn changed_files_are_promoted_and_bounded() {
    let files: Vec<Value> = (0..30).map(|i| json!({ "path": format!("src/f{i}.ts") })).collect();
    let slim = slim(json!({ "itemType": "file_change", "status": "completed", "data": { "item": { "result": { "files": files } } } }));
    let changed_files = slim["changedFiles"].as_array().unwrap();
    assert_eq!(changed_files.len(), 12);
    assert_eq!(changed_files[0], json!("src/f0.ts"));
}

/// a completed payload over a failed item is re-stamped failed
#[test]
fn completed_over_a_failed_item_is_restamped() {
    let slim = slim(json!({ "itemType": "command_execution", "status": "completed", "data": { "item": { "status": "failed", "command": "false" } } }));
    assert_eq!(slim["status"], json!("failed"));
}

/// a declined nested item re-stamps too, and a real success is left alone
#[test]
fn a_declined_item_restamps_and_a_success_does_not() {
    for status in ["declined", "completed"] {
        assert_eq!(slim(json!({ "status": "completed", "data": { "item": { "status": status } } }))["status"], json!(status));
    }
}

/// a compaction summary survives slimming, capped and flagged
#[test]
fn a_compaction_summary_survives() {
    // The marker reveals the provider's summary, so `summary` must be a field slimming keeps: it is top-level, and
    // only `data` is rebuilt from an allow-list. A real one runs to ~18 KB, so it meets the same 16 KiB wire cap as every
    // other string, and `truncated` points the row at `GET …/items/:itemId` for the rest.
    let short = "Summary of everything before this point.";
    assert_eq!(slim(json!({ "state": "compacted", "summary": short }))["summary"], json!(short), "a summary that fits is untouched");
    let slim = slim(json!({ "state": "compacted", "summary": "s".repeat(16_384 + 2_000) }));
    assert_eq!(slim["summary"].as_str().unwrap().len(), 16_384 + "…".len());
    assert_eq!(slim["truncated"], json!(true));
}

/// an agent's launch prompt survives slimming, capped and flagged, beside its at-rest mark
#[test]
fn a_launch_prompt_survives() {
    // The drill-in shows it at its top. A `task.started` row has no `data`, so nothing is rebuilt: the prompt is one
    // more top-level string. `promptTruncated` (the stored value is itself cut) is not the wire's to change.
    let short = json!({ "taskId": "t1", "agentKind": "agent", "prompt": "Read b.txt and report its first word." });
    assert_eq!(slim(short.clone()), short);
    let slim = slim(json!({ "taskId": "t1", "agentKind": "agent", "prompt": "p".repeat(16_384 + 2_000), "promptTruncated": true }));
    assert_eq!(slim["prompt"].as_str().unwrap().len(), 16_384 + "…".len());
    assert_eq!(slim["truncated"], json!(true));
    assert_eq!(slim["promptTruncated"], json!(true));
    assert_eq!(slim["taskId"], json!("t1"));
}

/// the cap counts UTF-8 bytes, not UTF-16 code units
#[test]
fn the_cap_counts_utf8_bytes() {
    // a UTF-16 count let a CJK string reach ~3x the stated cap, and an emoji string ~2x.
    for unit in ["世", "🙂"] {
        // Shift the byte boundary into an emoji pair.
        let huge = format!("a{}", unit.repeat(16_384));
        let slim = slim(json!({ "itemType": "error", "detail": huge, "data": {} }));
        let detail = slim["detail"].as_str().unwrap();
        assert!(detail.len() <= 16_384 + "…".len(), "{unit}: {} bytes exceeds the cap", detail.len());
        assert_eq!(slim["truncated"], json!(true));
        // Never split a surrogate pair: whole characters of the original, then the ellipsis.
        assert!(huge.starts_with(detail.strip_suffix('…').unwrap()), "{unit}: a split character");
    }
}

/// a multi-byte string below the wire cap stays complete
#[test]
fn a_multi_byte_string_below_the_cap_stays() {
    let detail = "世".repeat(100);
    let slim = slim(json!({ "itemType": "error", "detail": detail, "data": {} }));
    assert_eq!(slim["detail"], json!(detail));
    assert_eq!(slim.get("truncated"), None);
}

/// the task linkage bundle survives slimming so the roster still folds
#[test]
fn the_task_linkage_bundle_survives() {
    let slim = slim(json!({
        "taskId": "t1", "agentKind": "agent", "title": "Reviewer", "model": "opus", "status": "running",
        "data": { "rawOutput": { "stdout": "chatter" } }
    }));
    assert_eq!(slim["taskId"], json!("t1"));
    assert_eq!(slim["agentKind"], json!("agent"));
    assert_eq!(slim["title"], json!("Reviewer"));
    assert_eq!(slim["model"], json!("opus"));
}

/// a goal row's payload survives slimming whole: goal, change and previous
#[test]
fn a_goal_row_survives_whole() {
    // The client folds the thread's goal off the SLIMMED payload of a live `goal.updated` row, and the timeline
    // marker reads the same three fields, so they stay top-level and untouched, never rebuilt.
    let checked = json!({
        "goal": { "objective": "Make CI green", "status": "active", "rounds": 2, "lastCheck": "lint still fails", "tokenBudget": null },
        "change": "checked",
        "previous": { "objective": "Old aim", "status": "complete" }
    });
    assert_eq!(slim(checked.clone()), checked);
    let cleared = json!({ "goal": null, "change": "cleared", "previous": { "objective": "Old aim", "status": "active" } });
    assert_eq!(slim(cleared.clone()), cleared);
}

/// a goal row's strings meet the same wire cap as every other string, and nothing else moves
#[test]
fn a_goal_rows_strings_meet_the_cap() {
    let slim = slim(json!({
        "goal": { "objective": "Make CI green", "status": "active", "rounds": 3, "lastCheck": "c".repeat(16_384 + 500) },
        "change": "checked",
        "previous": { "objective": "Old aim", "status": "complete" }
    }));
    assert_eq!(slim["change"], json!("checked"));
    assert_eq!(slim["previous"], json!({ "objective": "Old aim", "status": "complete" }));
    let goal = &slim["goal"];
    assert_eq!(goal["objective"], json!("Make CI green"));
    assert_eq!(goal["status"], json!("active"));
    assert_eq!(goal["rounds"], json!(3));
    assert_eq!(goal["lastCheck"].as_str().unwrap().len(), 16_384 + "…".len());
    assert_eq!(slim["truncated"], json!(true));
    // Still a goal payload: the client's fold adopts what slimming leaves.
    assert!(parse_goal_updated_payload(&slim).is_some());
}

/// a small tool row that loses nothing is not flagged truncated
#[test]
fn a_row_that_loses_nothing_is_not_flagged() {
    let slim = slim(json!({
        "itemType": "command_execution", "status": "completed", "toolUseId": "tu-1",
        "data": { "toolCallId": "tu-1", "kind": "bash", "toolName": "Bash" }
    }));
    assert_eq!(slim.get("truncated"), None);
    assert_eq!(slim["data"], json!({ "toolCallId": "tu-1", "kind": "bash", "toolName": "Bash" }));
    assert_eq!(slim["toolUseId"], json!("tu-1"));
}

/// a Codex image_generation row keeps its image reference on the wire
#[test]
fn a_codex_image_row_keeps_its_reference() {
    let image_ref = json!({
        "images": [{ "attachmentId": "thread_1-uuid-png", "mimeType": "image/png", "width": 1, "height": 1, "caption": "a red fox" }],
        "revisedPrompt": "a red fox"
    });
    let once = slim(json!({ "itemType": "image_generation", "status": "completed", "toolUseId": "ig-1", "data": { "imageRef": image_ref } }));
    let read = image_tool_reference_of_activity_payload(&once).map(|found| rt::json::to_value(&found));
    assert_eq!(read.as_ref(), Some(&image_ref));
    assert_eq!(once.get("truncated"), None, "nothing was cut");
    assert_eq!(slim(once)["data"], json!({ "imageRef": image_ref }), "the same after a second slim");
}

/// ACP content blocks are summarised
#[test]
fn acp_content_blocks_are_summarised() {
    let slim = slim(json!({
        "itemType": "dynamic_tool_call",
        "data": { "content": [{ "type": "content", "content": { "type": "text", "text": "hello from acp" } }, { "type": "other" }] }
    }));
    assert_eq!(slim["data"]["rawOutput"], json!({ "content": "hello from acp" }));
}

// Not in the TS suite; the expected values are what the TS module answers.

/// A null command counts as one, output that is only fences gives a line count, and a value rebuilt or dropped flags the row.
#[test]
fn odd_tool_data_is_projected_as_ts_does() {
    for (data, expected) in [
        (json!({ "command": null, "input": { "command": "x" } }), json!({ "data": { "command": null }, "truncated": true })),
        (json!({ "rawOutput": "```\n```\n  \n```" }), json!({ "data": { "rawOutput": { "content": "3 lines" } }, "truncated": true })),
        (json!({ "rawOutput": "```" }), json!({ "data": {}, "truncated": true })),
        (json!({ "rawOutput": { "totalFiles": 1.5, "truncated": true } }), json!({ "data": { "rawOutput": { "totalFiles": 1.5, "truncated": true } }, "truncated": true })),
        (json!({}), json!({ "data": {} })),
    ] {
        assert_eq!(slim(json!({ "data": data })), expected, "{data}");
    }
}

/// Twelve levels in, a branch is dropped, and an object's row says so.
#[test]
fn a_branch_past_the_depth_limit_is_dropped() {
    let nest = |levels: usize| (0..levels).fold(json!(1), |inner, _| json!([inner]));
    let whole = json!({ "a": nest(11) });
    assert_eq!(slim(whole.clone()), whole);
    let emptied = (0..11).fold(json!([]), |inner, _| json!([inner]));
    assert_eq!(slim(json!({ "a": nest(12) })), json!({ "a": emptied, "truncated": true }));
}
