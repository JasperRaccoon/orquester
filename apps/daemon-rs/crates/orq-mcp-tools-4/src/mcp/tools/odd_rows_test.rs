//! Rows TS only casts: an odd field in one costs itself, never the row nor the list. No TS counterpart.
use super::catalog::catalog_family;
use super::direct_testing::{context, reply, run, tool};
use super::usage::usage_family;
use super::workflows::workflows_family;
use orq_contracts_1::mcp::daemon_api_contract::DaemonMethod::Get;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, ToolCaller};
use rt::testing::temp_dir;
use serde_json::{Value, json};
use std::rc::Rc;

const NOW: &str = "2026-09-22T12:00:00.000Z";

async fn called(api: &Rc<FakeDaemonApi>, tool: AnyOrquesterTool, args: Value) -> Value {
    run(&tool, args, context(api, NOW, ToolCaller::External)).await.unwrap()
}

#[rt::test]
async fn list_projects_keeps_odd_rows() {
    let api = FakeDaemonApi::new()
        .on(Get, "/api/workspaces", reply(200, json!([{ "name": "acme", "path": "/w/acme", "projectCount": 2, "gitAccountId": "g1", "createdAt": 5 }])))
        .on(Get, "/api/projects/recent", reply(200, json!([null, { "path": "/w/acme/api", "lastInteractedAt": NOW, "interactionCount": null }])))
        .on(Get, "/api/sessions", reply(200, json!([])))
        .on(Get, "/api/accounts", reply(200, json!([{ "id": "g1", "label": "Work", "login": "me", "provider": "github", "host": 7 }])))
        .on(Get, "/api/workspaces/acme/projects", reply(200, json!([
            { "name": "api", "workspace": "acme", "path": "/w/acme/api", "repoKey": null, "box": "later" },
            { "name": "web", "workspace": "acme", "path": "/w/acme/web" }
        ])));
    let listed = called(&api, tool(catalog_family(), "list_projects"), json!({ "includeArchived": false })).await;
    assert_eq!(listed, json!({
        "projects": [
            { "workspace": "acme", "name": "api", "path": "/w/acme/api", "isArchived": false, "lastInteractedAt": NOW, "openSessions": 0 },
            { "workspace": "acme", "name": "web", "path": "/w/acme/web", "isArchived": false, "openSessions": 0 }
        ],
        "workspaces": [{ "name": "acme", "gitAccount": { "label": "Work", "login": "me", "provider": "github" } }]
    }));
}

#[rt::test]
async fn list_conversations_keeps_odd_rows() {
    let dir = temp_dir("mcp-odd-");
    std::fs::create_dir_all(format!("{}/acme/api", dir.path())).unwrap();
    let api = FakeDaemonApi::new();
    api.set_roots(dir.path());
    let row = json!({ "id": "x", "agentRefId": "claude", "title": "T", "updatedAt": NOW, "home": "elsewhere", "preview": null });
    api.on(Get, "/api/registry", reply(200, json!({ "agents": [] }))).on(Get, "/api/agents/conversations", reply(200, json!({ "conversations": [row] })));
    let listed = called(&api, tool(catalog_family(), "list_conversations"), json!({ "project": "acme/api", "limit": 20 })).await;
    let titles: Vec<&Value> = listed["conversations"].as_array().unwrap().iter().map(|row| &row["title"]).collect();
    assert_eq!(titles, ["T"]);
}

#[rt::test]
async fn get_usage_keeps_odd_rows() {
    let window = json!({ "id": "acc-1", "label": "Work", "available": true, "stale": false, "session": { "percent": 12 }, "weekly": null });
    let token = json!({ "agent": "claude", "model": "opus", "day": "2026-09-22", "inputTokens": 1, "outputTokens": 1, "costUsd": 2, "costSource": "metered" });
    let chat = json!({ "day": "2026-09-22", "model": "grok-4", "turns": null, "inputTokens": 1, "outputTokens": 1, "cachedInputTokens": 0, "costUsd": 1 });
    let api = FakeDaemonApi::new()
        .on(Get, "/api/usage", reply(200, json!({ "agents": [{ "id": "codex", "available": true, "stale": false, "accounts": [window], "aggregate": { "strategy": "newest" } }] })))
        .on(Get, "/api/agent-accounts", reply(200, json!({ "accounts": [{ "id": "acc-9", "agent": "opencode" }, { "id": "acc-1", "agent": "codex", "email": "w@x.io", "createdAt": null }] })))
        .on(Get, "/api/usage/tokens", reply(200, json!({ "asOf": NOW, "rows": [token] })))
        .on(Get, "/api/usage/chat-threads", reply(200, json!({ "agent": "grok", "scope": "orquester-chats", "asOf": NOW, "rows": [chat] })));
    let args = json!({ "include": ["quota", "cost"], "bucket": "day", "days": 1, "refresh": false });
    let usage = called(&api, tool(usage_family(), "get_usage"), args).await;
    assert_eq!(usage["agents"][0]["accounts"][0]["email"], "w@x.io");
    assert_eq!(usage["cost"]["totalUsd"], 4, "the metered row and both agents' chats");
}

#[rt::test]
async fn list_workflows_keeps_an_input_of_an_unknown_type() {
    let inputs = json!([{ "name": "later", "type": "file" }, { "name": "ticket", "type": "string", "required": true }]);
    let workflow = json!({ "id": "wf-1", "name": "Fix", "triggers": [{ "type": "trigger.manual", "text": "Manual", "inputs": inputs }], "activeRuns": [] });
    let api = FakeDaemonApi::new().on(Get, "/api/workflows", reply(200, json!({ "workflows": [workflow] })));
    let listed = called(&api, tool(workflows_family(), "list_workflows"), json!({})).await;
    let expected = json!([{ "name": "later", "type": "file", "required": false }, { "name": "ticket", "type": "string", "required": true }]);
    assert_eq!(listed["workflows"][0]["inputs"], expected);
}
