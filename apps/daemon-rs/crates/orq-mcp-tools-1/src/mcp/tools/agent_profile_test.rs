//! The agent-profile tools run directly; `agent-profile.test.ts`, through the executor, is ported in orq-mcp-7.
use super::super::agent_profile_preview::{redact_url_credentials, unified_diff};
use super::agent_profile_family;
use orq_api_5::api_pkg::{AgentProfileAgentId, ApprovalPreviewSection, ApprovalPreviewWarningLevel, DAEMON_MCP_SERVERS_CHECK_ROUTE, agent_profile_preview_routes};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{CallContext, CallTurn, ScopeContext, ToolCaller};
use rt::Result;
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

async fn call(api: &Rc<FakeDaemonApi>, name: &str, args: Value) -> Result<Value> {
    let tool = agent_profile_family().iter().find(|tool| tool.name == name).unwrap().clone();
    let result = tool.run(args.as_object().unwrap().clone(), CallContext::new(context(api), CallTurn::external())).await?;
    Ok(Value::Object(result.as_object().unwrap().clone()))
}

async fn edit(api: &Rc<FakeDaemonApi>, change: Value) -> Result<Value> {
    call(api, "edit_agent_profile", json!({ "agent": "claude", "changes": [change] })).await
}

/// An MCP server whose TOKEN, EMAIL and REGION are set.
fn jira() -> Value {
    let set = |key: &str| json!({ "key": key, "set": true, "value": SECRET });
    json!({ "kind": "mcp", "item": item("mcp", "jira"), "mcp": { "name": "jira", "transport": "stdio", "command": "node", "args": ["jira.js"],
        "env": [set("TOKEN"), set("EMAIL"), set("REGION")], "advanced": { "timeout": 60000 } } })
}

/// get_agent_profile lists and filters a CLI's items, and never returns a secret's value
#[rt::test]
async fn reads_list_items_and_hide_secret_values() {
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, BASE, reply(snapshot(json!([item("mcp", "jira"), item("skill", "handoff")]))))
        .on(DaemonMethod::Get, &format!("{BASE}/items/mcp%3Ajira"), reply(jira()));
    let all = call(&api, "get_agent_profile", json!({ "agent": "claude" })).await.unwrap();
    assert_eq!((&all["counts"], &all["matched"]), (&json!({ "mcp": 1, "skill": 1 }), &json!(2)));
    let skills = call(&api, "get_agent_profile", json!({ "agent": "claude", "kind": "skill" })).await.unwrap();
    assert_eq!((skills["items"].as_array().unwrap().len(), &skills["items"][0]["id"]), (1, &json!("skill:handoff")));
    let detail = call(&api, "get_agent_profile", json!({ "agent": "claude", "itemId": "mcp:jira" })).await.unwrap();
    assert_eq!(detail["mcp"]["env"][0], json!({ "key": "TOKEN", "set": true }));
    assert!(!detail.to_string().contains(SECRET));
    let error = call(&api, "get_agent_profile", json!({ "itemId": "mcp:x" })).await.unwrap_err();
    assert_eq!(error.code(), Some("INVALID_ARGUMENT"));
}

/// edit_agent_profile update keeps, replaces, removes and adds secrets without reading their values
#[rt::test]
async fn an_update_keeps_the_secrets_it_does_not_name() {
    let path = format!("{BASE}/items/mcp%3Ajira");
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, &path, reply(jira()))
        .on(DaemonMethod::Put, &path, reply(json!({ "snapshot": snapshot(json!([item("mcp", "jira")])), "itemIds": ["mcp:jira"], "notes": [] })));
    let change = json!({ "action": "update", "id": "mcp:jira", "mcp": { "env": { "TOKEN": SECRET, "EMAIL": null, "EXTRA": "new", "ABSENT": null }, "advanced": { "timeout": null } } });
    let result = edit(&api, change).await.unwrap();
    assert_eq!((&result["changed"], &result["results"][0]["items"][0]["id"]), (&json!(1), &json!("mcp:jira")));
    assert!(!result.to_string().contains(SECRET));
    let put = api.calls.borrow().iter().find(|call| call.method == DaemonMethod::Put).unwrap().body.clone();
    assert_eq!(
        put,
        Some(json!({ "revision": "item-r1", "draft": { "kind": "mcp", "mcp": { "name": "jira", "transport": "stdio", "command": "node", "args": ["jira.js"],
            "env": [{ "key": "TOKEN", "value": SECRET }, { "key": "REGION", "keep": true }, { "key": "EXTRA", "value": "new" }] } } }))
    );
}

/// A malformed or unsupported batch is refused before any daemon request
#[rt::test]
async fn a_bad_batch_never_reaches_the_daemon() {
    let api = FakeDaemonApi::new();
    for change in [
        json!({ "action": "create" }),
        json!({ "action": "update", "id": "mcp:a" }),
        json!({ "action": "copy", "id": "mcp:a", "toAgent": "claude" }),
        json!({ "action": "create", "mcp": { "name": "x", "url": "https://x", "command": "y" } }),
        json!({ "action": "create", "mcp": { "name": "x", "command": "c", "env": { "TOKEN": { "ask": true } } } }),
    ] {
        assert_eq!(edit(&api, change.clone()).await.unwrap_err().code(), Some("INVALID_ARGUMENT"), "{change}");
    }
    assert!(api.calls.borrow().is_empty());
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
fn url_credentials_are_redacted_and_diffs_are_unified() {
    assert_eq!(redact_url_credentials("https://user:pw@git.example:8443/a@b?tag=@next#@end"), "https://***@git.example:8443/a@b?tag=@next#@end");
    assert_eq!(redact_url_credentials("git@github.com:o/r.git"), "git@github.com:o/r.git");
    let diff = unified_diff("a\nb\nc\n", "a\nB\nc\n", "old", "new");
    assert!(diff.contains("@@ -1,3 +1,3 @@\n a\n-b\n+B\n c"), "{diff}");
}
