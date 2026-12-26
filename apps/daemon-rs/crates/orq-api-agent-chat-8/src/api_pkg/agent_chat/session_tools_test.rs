//! Port of packages/api/src/agent-chat/session-tools.test.ts: the one test that goes through `slimActivityPayload`. The others
//! are beside `session_tools.rs` (see NOT_PORTED.md).
use super::*;
use serde_json::json;

/// a marked row keeps data.sessionTool through slimming; an unmarked MCP row has none
#[test]
fn a_marked_row_keeps_its_session_tool_through_slimming() {
    let slim = |data: Value| slim_activity_payload(&json!({ "itemType": "mcp_tool_call", "status": "completed", "data": data })).into_owned();
    let marked = slim(json!({
        "toolName": "mcp__orquester__echo",
        "input": { "text": "hi" },
        "result": { "content": [{ "type": "text", "text": "{}" }] },
        "sessionTool": { "name": "echo" }
    }));
    assert_eq!(marked["data"]["sessionTool"], json!({ "name": "echo" }));
    for name in ["mcp__github__list", "mcp__orquester__send_message"] {
        assert_eq!(slim(json!({ "toolName": name, "input": {} }))["data"].get("sessionTool"), None, "no marker, no session tool");
    }
}
