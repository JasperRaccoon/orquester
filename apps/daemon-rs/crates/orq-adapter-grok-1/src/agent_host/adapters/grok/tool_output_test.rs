//! Port of apps/daemon/src/agent-host/adapters/grok/tool-output.test.ts
//!
//! Tool-output bounding and coalescing: the rules that stop Grok's resend-everything `tool_call_update` from flooding the bus.
use super::*;
use serde_json::json;

fn bound(raw_output: Value) -> Rc<Value> {
    bound_raw_output(&Rc::new(raw_output))
}

/// long output keeps the specified 8000-character tail and truncation marker
#[test]
fn long_output_keeps_the_8000_character_tail_and_marker() {
    let text = "x".repeat(8_001) + "END";
    let bounded = bound(json!({ "stdout": text }));
    let tail = bounded["stdout"].as_str().unwrap().strip_prefix("[Earlier output truncated]").unwrap();
    assert_eq!(str16::trim_start(tail), "x".repeat(7_997) + "END");
}

/// boundRawOutput bounds Grok's cumulative text fields
#[test]
fn bound_raw_output_bounds_the_cumulative_text_fields() {
    let bounded = bound(json!({ "type": "Bash", "output_for_prompt": "y".repeat(10_001) + "END", "exit_code": 0 }));
    let output = bounded["output_for_prompt"].as_str().unwrap();
    assert!(output.len() < 10_000);
    assert!(output.ends_with("END"));
    assert_eq!(bounded["exit_code"], 0);
}

/// boundRawOutput bounds the BYTE ARRAY T3's list does not know about
#[test]
fn bound_raw_output_bounds_the_byte_array() {
    let mut bytes = vec![65; 10_001];
    bytes.push(90);
    let bounded = bound(json!({ "type": "Bash", "output": bytes }));
    let output = bounded["output"].as_array().unwrap();
    assert!(output.len() < 10_000);
    assert_eq!(output.last(), Some(&json!(90)));
}

/// boundRawOutput reaches one level into Grok's discriminated payload
#[test]
fn bound_raw_output_reaches_into_the_discriminated_payload() {
    let bounded = bound(json!({ "type": "ReadFile", "FileContent": { "content": "z".repeat(10_001) + "END", "total_lines": 4 } }));
    let content = bounded["FileContent"]["content"].as_str().unwrap();
    assert!(content.len() < 10_000);
    assert!(content.ends_with("END"));
    assert_eq!(bounded["FileContent"]["total_lines"], 4);
}

/// toolContentText joins and bounds the text entries
#[test]
fn tool_content_text_joins_and_bounds_the_text_entries() {
    let content = json!([
        { "type": "content", "content": { "type": "text", "text": " a " } },
        { "type": "diff", "path": "/x", "newText": "ignored" },
        { "type": "content", "content": { "type": "text", "text": "b" } }
    ]);
    assert_eq!(tool_content_text(Some(&content)).as_deref(), Some("a\nb"));
    assert_eq!(tool_content_text(Some(&json!([]))), None);
    assert_eq!(tool_content_text(None), None);
}

// --- Coalescing ---

const EMIT: CoalesceDecision = CoalesceDecision { emit: true, skipped: 0 };

fn snapshot(title: Option<&str>, status: Option<&str>, detail: Option<&str>) -> ToolCallSnapshot {
    ToolCallSnapshot { title: title.map(Into::into), status: status.map(Into::into), detail: detail.map(Into::into), ..Default::default() }
}
fn running(detail: String) -> ToolCallSnapshot {
    snapshot(Some("t"), Some("in_progress"), Some(&detail))
}
fn decide(previous: Option<&ToolCallSnapshot>, next: &ToolCallSnapshot, last_emitted_progress_length: Option<i64>, skipped_since_emit: i64) -> CoalesceDecision {
    decide_tool_emission(ToolEmissionInput { previous, next, last_emitted_progress_length, skipped_since_emit })
}

/// a terminal status always emits
#[test]
fn a_terminal_status_always_emits() {
    let previous = running("d".into());
    for status in ["completed", "failed"] {
        let next = ToolCallSnapshot { status: Some(status.into()), ..previous.clone() };
        assert_eq!(decide(Some(&previous), &next, None, 3), EMIT);
    }
}

/// a first sighting, a title change and a status change all emit
#[test]
fn a_first_sighting_a_title_and_a_status_change_all_emit() {
    assert!(decide(None, &snapshot(Some("t"), None, None), None, 0).emit);
    let previous = snapshot(Some("a"), Some("in_progress"), None);
    assert!(decide(Some(&previous), &snapshot(Some("b"), Some("in_progress"), None), None, 0).emit);
    assert!(decide(Some(&previous), &snapshot(Some("a"), Some("pending"), None), None, 0).emit);
}

/// an UNCHANGED update is not emitted and does not count as a skip
#[test]
fn an_unchanged_update_is_not_emitted_and_is_no_skip() {
    let content = Rc::new(json!([{ "type": "content", "content": { "type": "text", "text": "hi" } }]));
    let previous = ToolCallSnapshot { content: Some(content), ..running("d".into()) };
    assert_eq!(decide(Some(&previous), &previous.clone(), None, 4), CoalesceDecision { emit: false, skipped: 4 });
}

/// small growth is skipped until the coalesce limit
#[test]
fn small_growth_is_skipped_until_the_coalesce_limit() {
    let mut skipped = 0;
    let last_emitted = Some(0);
    for index in 1..=9 {
        let decision = decide(Some(&running("x".repeat(index - 1))), &running("x".repeat(index)), last_emitted, skipped);
        assert!(!decision.emit, "update {index} should coalesce");
        skipped = decision.skipped;
    }
    assert_eq!(decide(Some(&running("x".repeat(9))), &running("x".repeat(10)), last_emitted, skipped), EMIT);
}

/// big growth emits immediately, and a SHRINKING tail counts too
#[test]
fn big_growth_emits_and_a_shrinking_tail_counts_too() {
    assert!(decide(Some(&running("a".into())), &running("b".repeat(300)), Some(1), 0).emit);
    assert!(decide(Some(&running("b".repeat(300))), &running("c".into()), Some(300), 0).emit);
}

/// stdout growth emits even when the command detail stays unchanged
#[test]
fn stdout_growth_emits_when_the_detail_stays_unchanged() {
    let with_output = |text: String| ToolCallSnapshot { detail: Some("echo hi".into()), raw_output: Some(Rc::new(json!({ "output_for_prompt": text }))), ..Default::default() };
    assert!(decide(Some(&with_output(String::new())), &with_output("y".repeat(900)), Some(7), 0).emit);
}

// --- Kinds ---

/// the item map and the request map differ on `read` and on `search`
#[test]
fn the_item_map_and_the_request_map_differ() {
    use CanonicalRequestType as Request;
    use ToolLifecycleItemType as Item;
    assert_eq!(item_type_from_tool_kind(Some("read")), Item::DynamicToolCall);
    assert_eq!(request_type_from_tool_kind(Some("read")), Request::FileReadApproval);
    assert_eq!(item_type_from_tool_kind(Some("search")), Item::WebSearch);
    assert_eq!(request_type_from_tool_kind(Some("search")), Request::DynamicToolCall);
    assert_eq!(item_type_from_tool_kind(Some("execute")), Item::CommandExecution);
    assert_eq!(request_type_from_tool_kind(Some("execute")), Request::ExecCommandApproval);
    for kind in ["edit", "delete", "move"] {
        assert_eq!(item_type_from_tool_kind(Some(kind)), Item::FileChange);
        assert_eq!(request_type_from_tool_kind(Some(kind)), Request::FileChangeApproval);
    }
    assert_eq!(item_type_from_tool_kind(None), Item::DynamicToolCall);
}

/// the command comes from rawInput, then argv, then the title's backticks
#[test]
fn the_command_comes_from_raw_input_then_argv_then_the_title() {
    let command = |raw_input: Value, title| extract_tool_command(Some(&raw_input), title);
    assert_eq!(command(json!({ "variant": "Bash", "command": "echo hi" }), Some("Execute")).as_deref(), Some("echo hi"));
    assert_eq!(command(json!({ "command": ["ls", "-la"] }), None).as_deref(), Some("ls -la"));
    assert_eq!(command(json!({ "executable": "git", "args": ["status"] }), None).as_deref(), Some("git status"));
    assert_eq!(command(json!({}), Some("Write `/tmp/a.txt`")).as_deref(), Some("/tmp/a.txt"));
    assert_eq!(extract_tool_command(None, Some("Terminal")), None);
}

/// the vendor tool kind leads, because ACP's is absent on the first frame
///
/// A `write` used to land on `dynamic_tool_call` and render as a generic tool row rather than a file change.
#[test]
fn the_vendor_tool_kind_leads() {
    use ToolLifecycleItemType as Item;
    let item = |kind| item_type_from_tool_kind(acp_kind_from_vendor_kind(Some(kind)));
    assert_eq!(item("write"), Item::FileChange);
    assert_eq!(item("edit"), Item::FileChange);
    assert_eq!(item("execute"), Item::CommandExecution);
    assert_eq!(item("search"), Item::WebSearch);
    assert_eq!(item("read"), Item::DynamicToolCall);
    assert_eq!(item("list"), Item::DynamicToolCall);
    // An unknown vendor kind falls through to whatever ACP said.
    assert_eq!(acp_kind_from_vendor_kind(Some("enter_plan")), None);
    assert_eq!(acp_kind_from_vendor_kind(None), None);
}
