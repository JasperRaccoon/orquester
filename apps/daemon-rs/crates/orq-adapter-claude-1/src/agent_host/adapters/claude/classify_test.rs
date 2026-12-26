//! Port of apps/daemon/src/agent-host/adapters/claude/classify.test.ts
use super::*;

fn item(tool_name: &str) -> CanonicalItemType {
    classify_tool_item_type(tool_name, None)
}

/// "an MCP tool is an MCP call whatever words its name holds"
#[test]
fn an_mcp_tool_is_an_mcp_call_whatever_words_its_name_holds() {
    // The substring ladder read "create" first: a real GitHub MCP tool ran as a "File change".
    assert_eq!(item("mcp__github__create_issue"), CanonicalItemType::McpToolCall);
    assert_eq!(item("mcp__linear__update_issue_file"), CanonicalItemType::McpToolCall);
    assert_eq!(item("mcp__orchestrator__run_agent"), CanonicalItemType::McpToolCall);
    assert_eq!(item("mcp__shell__run_command"), CanonicalItemType::McpToolCall);
    assert_eq!(item("mcp__x__list"), CanonicalItemType::McpToolCall);
    // And its approval card is filed as an MCP tool's.
    assert_eq!(classify_request_type("mcp__github__create_issue"), CanonicalRequestType::PermissionApproval);
}

/// "the built-in tools keep their buckets"
#[test]
fn the_built_in_tools_keep_their_buckets() {
    assert_eq!(item("Bash"), CanonicalItemType::CommandExecution);
    assert_eq!(item("Write"), CanonicalItemType::FileChange);
    assert_eq!(item("Edit"), CanonicalItemType::FileChange);
    assert_eq!(item("Agent"), CanonicalItemType::CollabAgentToolCall);
    assert_eq!(item("Workflow"), CanonicalItemType::CollabAgentToolCall);
    assert_eq!(item("TaskCreate"), CanonicalItemType::DynamicToolCall);
    // The task tools CLAUDE_CODE_ENABLE_TODO_TOOLS turns on are to-do bookkeeping, never edits.
    for tool in ["TaskUpdate", "TaskList", "TaskGet", "TodoWrite"] {
        assert_eq!(item(tool), CanonicalItemType::DynamicToolCall, "{tool}");
        assert_eq!(classify_request_type(tool), CanonicalRequestType::DynamicToolCall, "{tool}");
    }
    assert_eq!(item("mcp__todo__todowrite"), CanonicalItemType::McpToolCall);
    assert_eq!(item("WebSearch"), CanonicalItemType::WebSearch);
}

/// Not in the TS suite: the summaries, read off `summarizeToolRequest` under Node 24.
#[test]
fn a_tool_request_is_summarised_in_one_line() {
    let summary = |tool_name: &str, input: &str| summarize_tool_request(tool_name, &try_parse_json_record(input).unwrap());
    let table = [
        ("Read", r#"{"file_path":null,"path":" /a/B.PNG "}"#, "/a/B.PNG".to_owned()),
        ("Bash", r#"{"command":null,"cmd":"  ls -la "}"#, "Bash: ls -la".to_owned()),
        ("Bash", r#"{"command":" ","b":1.0}"#, r#"Bash: {"command":" ","b":1}"#.to_owned()),
        (
            "Workflow",
            r#"{"script":"export const meta = { name: 'it\\'s \"a\\😀\"', description: `two` }"}"#,
            "it's \"a😀\": two".to_owned(),
        ),
        ("Workflow", r#"{"script":"","name":" saved "}"#, "saved".to_owned()),
        ("Workflow", r#"{"scriptPath":"/x.js"}"#, "/x.js".to_owned()),
        ("Agent", r#"{"description":" ","prompt":" go "}"#, "go".to_owned()),
    ];
    for (tool_name, input, expected) in table {
        assert_eq!(summary(tool_name, input), expected, "{tool_name} {input}");
    }
    let long = summary("Grep", &format!(r#"{{"pattern":"{}"}}"#, "x".repeat(500)));
    assert_eq!(long, format!(r#"Grep: {{"pattern":"{}..."#, "x".repeat(385)));
}
