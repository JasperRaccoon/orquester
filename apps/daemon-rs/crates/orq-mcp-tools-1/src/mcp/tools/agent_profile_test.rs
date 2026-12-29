//! The agent-profile tools run directly; `agent-profile.test.ts`, through the executor, is ported in orq-mcp-7.
use super::super::agent_profile_preview::unified_diff;
use super::agent_profile_family;
use orq_api_5::api_pkg::{AgentProfileAgentId, ApprovalPreviewSection, ApprovalPreviewWarningLevel, DAEMON_MCP_SERVERS_CHECK_ROUTE, agent_profile_preview_routes};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{ScopeContext, ToolCaller};
use rt::abort::AbortController;
use serde_json::{Value, json};
use std::rc::Rc;

const BASE: &str = "/api/agent-profile/claude";
const SECRET: &str = "private-profile-credential";

fn reply(body: Value) -> DaemonResponse {
    DaemonResponse { status: 200, body }
}

fn item(kind: &str, name: &str) -> Value {
    json!({ "id": format!("{kind}:{name}"), "kind": kind, "name": name, "enabled": true, "toggleable": true, "editable": true, "deletable": true, "locked": false,
        "source": { "type": "user", "label": "User" }, "revision": "item-r1", "warnings": [] })
}

fn snapshot(items: Value) -> Value {
    json!({ "agent": "claude", "installed": true, "revision": "snapshot-r1", "items": items, "fileErrors": [], "readAt": "2026-09-29T12:00:00Z",
        "instructions": { "path": "/home/u/.claude/CLAUDE.md", "exists": true, "bytes": 6, "lines": 1, "revision": "instructions-r1", "warnings": [] } })
}

fn context(api: &Rc<FakeDaemonApi>) -> ScopeContext {
    ScopeContext { api: api.clone(), signal: AbortController::new().signal(), now: Rc::new(|| 0), caller: ToolCaller::External }
}

/// The card of a skill edit shows the change as a diff
#[rt::test]
async fn a_skill_edit_shows_its_diff() {
    let detail = json!({ "kind": "skill", "item": item("skill", "handoff"), "document": { "frontmatter": { "description": "Old" }, "body": "one\ntwo\n" }, "files": [] });
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, BASE, reply(snapshot(json!([item("skill", "handoff")]))))
        .on(DaemonMethod::Get, &format!("{BASE}/items/skill%3Ahandoff"), reply(detail));
    let tool = agent_profile_family().iter().find(|tool| tool.name == "edit_agent_profile").unwrap().clone();
    let args = json!({ "agent": "claude", "changes": [{ "action": "update", "id": "skill:handoff", "skill": { "body": "one\nthree\n" } }] });
    let card = tool.approval(args.as_object().unwrap().clone(), context(&api)).unwrap().await.unwrap();
    let diff = card.sections.iter().find_map(|section| if let ApprovalPreviewSection::Diff { unified_diff, .. } = section { Some(unified_diff.clone()) } else { None }).unwrap();
    assert!(diff.contains("\n-two\n+three"), "{diff}");
    assert!(card.pins.is_some_and(|pins| !pins.is_empty()));
}

/// Every definition a plugin's own files carry of each server it provides is checked, one named by its place in a list too; the server is
/// flagged when any of them points at this daemon
#[rt::test]
async fn every_definition_of_a_plugins_server_is_checked() {
    let file = |path: &str, text: Value| json!({ "path": path, "size": 1, "sha256": path, "text": text.to_string() });
    let preview = json!({
        "marketplace": "m", "plugin": "p", "commit": "abc",
        "source": { "type": "local", "complete": true, "files": [
            file("1.0/.mcp.json", json!({ "mcpServers": { "orq": { "url": "https://old.example", "headers": { "A": "a", "N": 1 } } } })),
            file("2.0/.mcp.json", json!({ "orq": { "command": "node", "args": ["x.js"], "env": { "T": SECRET } } })),
            file("list.json", json!({ "mcpServers": [{ "url": "https://list.example" }] })),
            file("README.md", json!({ "orq": { "url": "https://not-json.example" } })),
        ] },
        "provides": { "skills": [], "commands": [], "agents": [], "hooks": [], "mcpServers": [
            { "name": "0", "envKeys": [], "headerKeys": [] }, { "name": "orq", "command": "node", "args": ["x.js"], "envKeys": ["T"], "headerKeys": [] }
        ] }
    });
    let api = FakeDaemonApi::new().on(DaemonMethod::Get, &agent_profile_preview_routes::plugin_preview(AgentProfileAgentId::Claude, "m", "p"), reply(preview)).on_fn(
        DaemonMethod::Post,
        DAEMON_MCP_SERVERS_CHECK_ROUTE,
        |call| {
            let bearer = call.body.as_ref().is_some_and(|body| body["values"].as_array().unwrap().contains(&json!(SECRET)));
            Ok(reply(json!({ "reason": if bearer { json!("bearer") } else { Value::Null } })))
        },
    );
    let tool = agent_profile_family().iter().find(|tool| tool.name == "edit_agent_profile").unwrap().clone();
    let args = json!({ "agent": "claude", "changes": [{ "action": "create", "plugin": { "plugin": "p", "marketplace": "m" } }] });
    let card = tool.approval(args.as_object().unwrap().clone(), context(&api)).unwrap().await.unwrap();
    let checked: Vec<Value> = api.calls.borrow().iter().filter(|call| call.path == DAEMON_MCP_SERVERS_CHECK_ROUTE).map(|call| call.body.clone().unwrap()).collect();
    assert_eq!(
        checked,
        [
            json!({ "agent": "claude", "name": "0", "url": "https://list.example", "values": [] }),
            json!({ "agent": "claude", "name": "0", "values": [] }),
            json!({ "agent": "claude", "name": "orq", "url": "https://old.example", "values": ["a"] }),
            json!({ "agent": "claude", "name": "orq", "values": [SECRET, "x.js", "node"] }),
        ],
        "the second version points at this daemon: nothing after it is asked"
    );
    let danger = |section: &ApprovalPreviewSection| matches!(section, ApprovalPreviewSection::Warning { level: ApprovalPreviewWarningLevel::Danger, text } if text.contains("\"orq\" points at this Orquester"));
    assert!(card.sections.iter().any(danger));
}

#[test]
fn a_unified_diff_has_its_hunk_header_and_context() {
    let diff = unified_diff("a\nb\nc\n", "a\nB\nc\n", "old", "new");
    assert!(diff.contains("@@ -1,3 +1,3 @@\n a\n-b\n+B\n c"), "{diff}");
}
