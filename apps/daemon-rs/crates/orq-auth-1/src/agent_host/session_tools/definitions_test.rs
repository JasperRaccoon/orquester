//! Port of apps/daemon/src/agent-host/session-tools/definitions.test.ts
use crate::session_tools::testing::{TestChatTool, test_chat_tool};
use orq_agent_host_session_tools_2::agent_host::session_tools::definitions::serialize_chat_tools;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, ToolArgs};
use serde_json::json;
use zod::{ZodRawShape, z};

fn tool(name: &str, input: ZodRawShape) -> AnyOrquesterTool {
    test_chat_tool(TestChatTool::new(name, input, |_: ToolArgs, _| async { Ok(ToolArgs::new()) }))
}

/// serialized tools preserve argument names that are JSON Schema keywords
#[rt::test]
async fn argument_names_that_are_schema_keywords_stay() {
    let input = z::shape([("$schema", z::string()), ("nested", z::object([("$schema", z::string())]))]);
    let listed = serialize_chat_tools(&[tool("keyword_fields", input)]).await.unwrap();
    let schema = &listed[0].input_schema;
    let keys = |of: &serde_json::Value| of.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&schema["properties"]), ["$schema", "nested"]);
    assert_eq!(schema["required"], json!(["$schema", "nested"]));
    let nested = &schema["properties"]["nested"];
    assert_eq!(keys(&nested["properties"]), ["$schema"]);
    assert_eq!(nested["required"], json!(["$schema"]));
}
