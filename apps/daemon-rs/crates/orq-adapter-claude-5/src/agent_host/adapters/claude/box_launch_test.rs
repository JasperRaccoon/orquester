//! What `boxes/launch.test.ts` (box starts end to end) leaves open of a box launch: which of the account's servers win and in what order, where
//! a "Run in box" server's secrets go, and which frames say the login was refused.
use super::*;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::{McpBridgeStdioTarget, McpBridgeTarget};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::McpBridgedServer;
use rt::testing::temp_dir;

fn doc(value: Value) -> Doc {
    value.as_object().unwrap().clone()
}

/// Local scope wins over user scope, a definition no spec can be made of is skipped, and the names come as a JS object has them.
#[rt::test]
async fn the_accounts_servers_are_its_user_and_local_scopes_in_js_order() {
    let root = temp_dir("orq-claude-box-");
    let config = json!({
        "mcpServers": { "b": { "command": "user-b" }, "a": { "command": "user-a" }, "odd": 3 },
        "projects": {
            "/work": { "mcpServers": { "a": { "command": "local-a" }, "b": "odd", "7": { "command": "local-7" } } },
            "/other": { "mcpServers": { "c": { "command": "other" } } },
        },
    });
    root.write(".claude.json", config.to_string());

    let found = account_mcp_servers(&root.join(".claude.json"), "/work").await;
    let defs: Vec<(&str, &Value)> = found.defs.iter().map(|(name, def)| (name.as_str(), &def["command"])).collect();
    assert_eq!(defs, [("7", &json!("local-7")), ("b", &json!("user-b")), ("a", &json!("local-a"))]);
    // The bridges are asked for in the order the servers were met.
    assert_eq!(found.specs.iter().map(|spec| spec.name.as_str()).collect::<Vec<_>>(), ["b", "a", "7"]);

    for text in ["not json", "[]", "{}"] {
        root.write(".claude.json", text);
        assert!(account_mcp_servers(&root.join(".claude.json"), "/work").await.defs.is_empty(), "{text}");
    }
    assert!(account_mcp_servers(&root.join("absent.json"), "/work").await.specs.is_empty());
}

#[test]
fn a_run_in_box_servers_secrets_leave_the_file_for_the_clis_env() {
    let servers = IndexMap::from([
        ("bridged".to_owned(), doc(json!({ "command": "host-only", "env": { "K": "host-secret" } }))),
        ("one".to_owned(), doc(json!({ "command": "x", "env": { "api-key𝒦": "s1", "n": 4 }, "args": ["a"] }))),
        ("two".to_owned(), doc(json!({ "type": "http", "url": "https://h", "headers": { "Authorization": "s2" }, "env": "odd" }))),
        ("direct".to_owned(), doc(json!({ "type": "http", "url": "https://d" }))),
    ]);
    let in_box = ["one", "two"].map(|name| claude_mcp_spec(name, &Value::Object(servers[name].clone())).unwrap()).to_vec();
    let target = McpBridgeStdioTarget { command: "host-only".into(), args: vec![], cwd: None, env: Default::default() };
    let bridge = McpBridgedServer {
        name: "bridged".into(),
        server_id: "s1".into(),
        target: McpBridgeTarget::Stdio(target),
        command: "/opt/orq-agent".into(),
        args: vec!["mcp-bridge".into(), "s1".into()],
    };
    let plan = McpBridgePlan { bridged: vec![bridge], in_box, direct: vec![] };

    let mut env = Env::new();
    assert_eq!(
        json::stringify(&rewrite_servers(&servers, &plan, &mut env)),
        concat!(
            r#"{"bridged":{"type":"stdio","command":"/opt/orq-agent","args":["mcp-bridge","s1"]},"#,
            // A character past the BMP is two UTF-16 units, so two underscores.
            r#""one":{"command":"x","env":{"api-key𝒦":"${ORQ_MCP_0_E_API_KEY__}"},"args":["a"]},"#,
            r#""two":{"type":"http","url":"https://h","headers":{"Authorization":"${ORQ_MCP_1_H_AUTHORIZATION}"},"env":"odd"},"#,
            r#""direct":{"type":"http","url":"https://d"}}"#
        )
    );
    let moved: Vec<(&str, &str)> = env.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
    assert_eq!(moved, [("ORQ_MCP_0_E_API_KEY__", "s1"), ("ORQ_MCP_1_H_AUTHORIZATION", "s2")]);
}

#[test]
fn a_refused_login_is_a_401_retry_or_the_authentication_error_that_ends_a_request() {
    for frame in [
        json!({ "type": "system", "subtype": "api_retry", "error_status": 401 }),
        json!({ "type": "system", "subtype": "api_retry", "error_status": 500, "error": "authentication_failed" }),
        json!({ "type": "assistant", "error": "authentication_failed" }),
    ] {
        assert!(is_box_login_refusal(&frame), "{frame}");
    }
    for frame in [
        json!({ "type": "system", "subtype": "api_retry", "error_status": 529, "error": "overloaded" }),
        json!({ "type": "system", "subtype": "api_retry", "error_status": "401" }),
        json!({ "type": "system", "subtype": "init", "error": "authentication_failed" }),
        json!({ "type": "assistant", "error": "rate_limit" }),
        json!({ "type": "result", "error": "authentication_failed" }),
        json!(null),
    ] {
        assert!(!is_box_login_refusal(&frame), "{frame}");
    }
}
