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

/// Not in the TS suite: the ladder's other buckets, read off `classify.ts` under Node 24.
#[test]
fn the_other_tools_land_in_their_buckets() {
    use CanonicalItemType as Item;
    use CanonicalRequestType as Request;
    let table = [
        ("Read", r#"{"file_path":"/a.b/c"}"#, Item::DynamicToolCall, Request::FileReadApproval, "Tool call"),
        ("read file", r#"{"path":"x.SVG"}"#, Item::ImageView, Request::FileReadApproval, "Image view"),
        // `??`: an empty `file_path` hides `path`.
        ("Read", r#"{"file_path":"","path":"y.png"}"#, Item::DynamicToolCall, Request::FileReadApproval, "Tool call"),
        ("ImageGen", "{}", Item::ImageView, Request::DynamicToolCall, "Image view"),
        ("NotebookEdit", "{}", Item::FileChange, Request::FileChangeApproval, "File change"),
        ("web search", "{}", Item::WebSearch, Request::FileReadApproval, "Web search"),
        ("use_mcp", "{}", Item::McpToolCall, Request::PermissionApproval, "MCP tool call"),
        ("Terminal", "{}", Item::CommandExecution, Request::CommandExecutionApproval, "Command run"),
        (" ToolSearch ", "{}", Item::DynamicToolCall, Request::FileReadApproval, "Tool call"),
        ("WebFetch", "{}", Item::DynamicToolCall, Request::DynamicToolCall, "Tool call"),
    ];
    for (tool_name, input, item_type, request_type, title) in table {
        let input = try_parse_json_record(input).unwrap();
        assert_eq!(classify_tool_item_type(tool_name, Some(&input)), item_type, "{tool_name}");
        assert_eq!(classify_request_type(tool_name), request_type, "{tool_name}");
        assert_eq!(title_for_tool(item_type), title, "{tool_name}");
    }
}

/// "a cut summary never ends in half a character"
#[test]
fn a_cut_summary_never_ends_in_half_a_character() {
    let faces = |count: usize| "\u{1f600}".repeat(count);
    let long = format!("a{}", faces(300));
    let summary = |tool: &str, key: &str, value: &str| summarize_tool_request(tool, &Map::from_iter([(key.to_owned(), value.into())]));
    assert_eq!(summary("Bash", "command", &long), format!("Bash: a{}", faces(199)));
    assert_eq!(summary("Agent", "prompt", &long), format!("a{}", faces(99)));
    assert_eq!(summary("Other", "x", &format!("b{long}")), format!("Other: {{\"x\":\"ba{}...", faces(194)));
}

/// Not in the TS suite: a denial and a result's text, read off `classify.ts` under Node 24.
#[test]
fn a_tool_result_is_read_loosely() {
    assert!(is_cli_denial_result(true, "\u{feff} \n<tool_use_error>x"));
    assert!(!is_cli_denial_result(false, "<tool_use_error>x"));
    assert!(!is_cli_denial_result(true, "x <tool_use_error>"));
    for (text, reason) in [
        (" <tool_use_error> no </tool_use_error> tail", "no"),
        ("<tool_use_error>a</tool_use_error>b</tool_use_error>", "a</tool_use_error>b"),
        ("plain </tool_use_error>x", "plain"),
        (" plain ", "plain"),
    ] {
        assert_eq!(cli_denial_reason(text), reason);
    }
    let blocks = r#"["a",null,1,{"type":"text","text":"b"},{"type":"image","text":"c"},{"type":"text","text":3},["d"]]"#;
    assert_eq!(extract_text_content(Some(&json::parse(blocks).unwrap())), "ab");
    assert_eq!(extract_text_content(Some(&json::parse(r#"{"type":"text","text":"x"}"#).unwrap())), "");
    assert_eq!(extract_text_content(None), "");
    for (value, expected) in [("2.9", Some(2)), ("-0.5", None), (r#""3""#, None), ("null", None), ("0", Some(0))] {
        assert_eq!(non_negative_int(Some(&json::parse(value).unwrap())), expected, "{value}");
    }
}
