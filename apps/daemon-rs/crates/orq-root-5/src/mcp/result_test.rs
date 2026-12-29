//! Port of apps/daemon/src/mcp/result.test.ts: here because it needs `todos.rs`, which `orq-mcp-1` cannot see.
use crate::todos::TodoError;
use orq_config_3::config_pkg::fs::FsSandboxError;
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::{SafeToolErrorContent, ok, to_safe_tool_error};
use rt::Error;
use rt::json::{Map, Value, stringify};
use serde_json::json;

/// `ok({ key: text })`: its text and its structured content.
fn result_of(key: &str, text: &str) -> (String, Map<String, Value>) {
    let result = ok(Map::from_iter([(key.to_owned(), text.into())]));
    (result.content[0].as_text().unwrap().to_owned(), result.structured_content.unwrap())
}

/// "oversized MCP results remain byte-bounded, flagged and valid UTF-8"
#[test]
fn oversized_results_remain_byte_bounded_flagged_and_valid_utf8() {
    for unit in ["x", "😀"] {
        let text = unit.repeat(if unit == "x" { 60_100 } else { 40_000 });
        let (shown, structured) = result_of("text", &text);
        assert!(!shown.contains('\u{FFFD}'));
        assert!(shown.len() <= 60_000);
        assert_eq!(structured["truncated"], json!(true));
        assert!(shown.starts_with(&format!("{{\"text\":\"{}", rt::str16::slice(&text, 0, 20))));
    }
}

/// "the MCP result cap accepts exactly 60000 bytes and flags one byte over"
#[test]
fn the_result_cap_accepts_exactly_60000_bytes_and_flags_one_over() {
    let exact = json!({ "s": "a".repeat(59_992) });
    assert_eq!(stringify(&exact).len(), 60_000);
    assert_eq!(Value::Object(result_of("s", &"a".repeat(59_992)).1), exact);
    let (shown, structured) = result_of("s", &"a".repeat(59_993));
    assert_eq!(structured["truncated"], json!(true));
    assert!(shown.len() <= 60_000);
}

fn content(code: &str, message: &str, detail: Option<Value>) -> SafeToolErrorContent {
    SafeToolErrorContent { code: code.into(), message: message.into(), detail }
}

/// "ToolError surfaces code and message; sandbox errors never echo the path; unknown errors are generic"
#[test]
fn tool_errors_surface_and_other_errors_leak_nothing() {
    let a = to_safe_tool_error(&ToolError::with_detail("SESSION_NOT_FOUND", "No session abc", json!({ "id": "abc" })).into());
    assert!(a.is_error);
    assert_eq!(a.text(), "SESSION_NOT_FOUND: No session abc");
    assert_eq!(a.structured_content, content("SESSION_NOT_FOUND", "No session abc", Some(json!({ "id": "abc" }))));
    let b = to_safe_tool_error(&FsSandboxError::new("Path is outside the sandbox: /etc/shadow").into());
    assert!(!b.text().contains("/etc/shadow"));
    assert_eq!(b.structured_content.code, "PATH_NOT_ALLOWED");

    // The detail stays server-side: logged, never returned.
    let c = to_safe_tool_error(&Error::new("ENOENT /home/alice/.ssh/id_rsa"));
    assert!(!c.text().contains("/home/alice"));
    assert_eq!(c.structured_content.code, "INTERNAL");
}

/// "TodoError maps its status to a code and keeps its (safe) message"
#[test]
fn todo_error_maps_its_status_to_a_code_and_keeps_its_message() {
    let of = |status: i64, message: &str| to_safe_tool_error(&TodoError::new(status, message).into());
    let not_found = of(404, "todo not found");
    assert_eq!(not_found.structured_content, content("NOT_FOUND", "todo not found", None));
    assert_eq!(not_found.text(), "NOT_FOUND: todo not found");
    assert_eq!(of(400, "bad").structured_content.code, "INVALID_ARGUMENT");
    assert_eq!(of(409, "clash").structured_content.code, "CONFLICT");
    assert_eq!(of(503, "read-only").structured_content.code, "UNAVAILABLE");
}

/// "an error message is capped whatever it echoes: at most 4_000 code points, a cut one ending in …"
#[test]
fn an_error_message_is_capped_whatever_it_echoes() {
    let junk = "z".repeat(2 * 1024 * 1024);
    let echoing = [
        to_safe_tool_error(&ToolError::new("SESSION_NOT_FOUND", format!("No session with id \"{junk}\". Use list_sessions.")).into()),
        to_safe_tool_error(&TodoError::new(404, format!("No todo list \"{junk}\"")).into()),
    ];
    for e in &echoing {
        let SafeToolErrorContent { code, message, .. } = &e.structured_content;
        assert!(message.chars().count() <= 4_000, "{code}: {} code points", message.chars().count());
        assert!(message.ends_with("z…"), "{code}: the cut is marked");
        assert_eq!(e.text(), format!("{code}: {message}"), "{code}: the text carries the same capped message");
    }
    // A message within the cap is untouched, detail included.
    let detail = json!({ "approvals": ["r1"] });
    let short = to_safe_tool_error(&ToolError::with_detail("PENDING_REQUEST", "Answer the agent first.", detail.clone()).into());
    assert_eq!(short.structured_content, content("PENDING_REQUEST", "Answer the agent first.", Some(detail)));
}
