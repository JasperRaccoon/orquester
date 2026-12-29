//! Port of apps/daemon/src/mcp/tools/agent-profile.test.ts
//!
//! The agent-profile family: `get_agent_profile` / `edit_agent_profile` run through
//! the executor as an external caller (full trust, no card), and the chat cases: batch validation before the card, secret values only from
//! the card, flagged values, daemon-pointing warnings, preview completeness per item kind, pins and `PREVIEW_STALE`.
use crate::assert_matches_re;
use crate::support::*;
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{ApprovalFamily, ApprovalKind};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::approval_double::{CardAnswer, FakeApprovalPort};
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalOutcome, ApprovedOutcome, ThreadCaller};
use rt::{json, str16};
use serde::Serialize;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

type Api = Rc<FakeDaemonApi>;
type Port = Rc<FakeApprovalPort>;

const SECRET: &str = "private-profile-credential";
const BASE: &str = "/api/agent-profile/claude";
const MCP_PATH: &str = "/api/agent-profile/claude/items/mcp%3Ajira";
const CHECK: &str = "/api/agent-profile/daemon-mcp-servers/check";

fn at(path: &str) -> String {
    format!("{BASE}/{path}")
}
fn instructions() -> Value {
    json!({ "path": "/home/u/.claude/CLAUDE.md", "exists": true, "bytes": 6, "lines": 1, "revision": "instructions-r1", "warnings": [] })
}
fn conflict() -> Value {
    json!({ "error": { "code": "PROFILE_CONFLICT", "message": "Changed on disk." } })
}
fn item(kind: &str, name: &str) -> Value {
    json!({
        "id": format!("{kind}:{name}"), "kind": kind, "name": name, "enabled": true, "toggleable": true, "editable": true, "deletable": true,
        "locked": false, "source": { "type": "user", "label": "User" }, "revision": "item-r1", "warnings": [],
    })
}
fn snapshot_of(items: impl Serialize, agent: &str) -> Value {
    json!({
        "agent": agent, "installed": true, "revision": "snapshot-r1", "instructions": instructions(), "items": items, "fileErrors": [],
        "readAt": "2026-09-29T12:00:00Z",
    })
}
fn snapshot(items: impl Serialize) -> Value {
    snapshot_of(items, "claude")
}
fn mcp_detail() -> Value {
    json!({
        "kind": "mcp", "item": item("mcp", "jira"),
        "mcp": {
            "name": "jira", "transport": "stdio", "command": "node", "args": ["jira.js"],
            "env": [{ "key": "TOKEN", "set": true }, { "key": "EMAIL", "set": true }, { "key": "REGION", "set": true }], "advanced": { "timeout": 60000 },
        },
    })
}
/// [`mcp_detail`] of an http server at `url`.
fn remote_detail(item: Value, url: &str) -> Value {
    json!({ "kind": "mcp", "item": item, "mcp": { "name": "jira", "transport": "http", "url": url } })
}
fn mutation() -> Value {
    json!({ "snapshot": snapshot([item("mcp", "jira"), item("skill", "unrelated")]), "itemIds": ["mcp:jira"], "notes": [] })
}

/// The structured content, as the error when the call was refused.
fn unwrap(result: &CallToolResult) -> Result<Value, Value> {
    if is_error(result) { Err(body(result)) } else { Ok(body(result)) }
}
/// An external caller: full trust, no card.
async fn call(api: &Api, name: &str, args: Value) -> Result<Value, Value> {
    unwrap(&execute(&approvals(None), api, EXTERNAL, name, args).await)
}
async fn get(api: &Api, args: Value) -> Result<Value, Value> {
    call(api, "get_agent_profile", args).await
}
/// `changes`: the batch, an array.
async fn edit(api: &Api, agent: &str, changes: Value) -> Result<Value, Value> {
    call(api, "edit_agent_profile", json!({ "agent": agent, "changes": changes })).await
}
fn thread() -> ThreadCaller {
    ThreadCaller { thread_id: "t1".into(), title: "Chat".into(), cwd: "/tmp".into(), ..chat_of("") }
}
/// A chat caller and an approval port double.
async fn chat_as(api: &Api, port: &Port, who: ThreadCaller, args: Value) -> Result<Value, Value> {
    unwrap(&execute(&approvals(Some(port)), api, who, "edit_agent_profile", args).await)
}
async fn chat(api: &Api, port: &Port, changes: Value) -> Result<Value, Value> {
    chat_as(api, port, thread(), json!({ "agent": "claude", "changes": changes })).await
}

/// The refusal `{code, message, detail?}`, its code checked.
#[track_caller]
fn rejects(result: Result<Value, Value>, code: &str) -> Value {
    let error = result.expect_err(code);
    assert_eq!(error["code"], code, "{error}");
    error
}
/// The last request of that method and path.
#[track_caller]
fn request(api: &Api, method: &str, path: &str) -> Value {
    let found = calls(api).into_iter().rfind(|entry| entry["method"] == method && entry["path"] == path);
    found.unwrap_or_else(|| panic!("no {method} {path}"))
}
fn writes(api: &Api) -> Vec<Value> {
    calls(api).into_iter().filter(|entry| entry["method"] != "GET" && entry["path"] != CHECK).collect()
}
#[track_caller]
fn no_value(value: &impl Serialize, secret: &str) {
    assert!(!json::stringify(value).contains(secret), "credential escaped");
}
#[track_caller]
fn no_secret(value: &impl Serialize) {
    no_value(value, SECRET);
}
/// The nth card's sections of one kind.
fn sections_of(port: &Port, nth: usize, kind: &str) -> Vec<Value> {
    card(port, nth).sections.iter().map(json::to_value).filter(|section| section["kind"] == kind).collect()
}
/// The rows of the first card's first `fields` section.
fn rows(port: &Port) -> Vec<Value> {
    sections_of(port, 0, "fields")[0]["rows"].as_array().unwrap().clone()
}
fn row(port: &Port, label: &str) -> Value {
    rows(port).into_iter().find(|row| row["label"] == label).unwrap_or(Value::Null)
}
/// The first card has a warning of `level` whose text matches.
#[track_caller]
fn assert_warning(port: &Port, level: Option<&str>, pattern: &str) {
    let re = rt::Regex::new(pattern, "").unwrap();
    let warnings = sections_of(port, 0, "warning");
    let found = warnings.iter().any(|warning| level.is_none_or(|level| warning["level"] == level) && re.test(&text_of(warning, "text")));
    assert!(found, "no {pattern} in {}", json::stringify(&warnings));
}
fn sha(digit: &str) -> String {
    digit.repeat(64)
}

fn denying() -> Port {
    FakeApprovalPort::answering(ApprovalOutcome::Denied { approval_id: String::new(), reason: None })
}
/// Approves after `before` ran.
fn after(before: impl Fn() + 'static) -> Port {
    FakeApprovalPort::answering(CardAnswer::with(move |_| {
        before();
        ApprovalOutcome::approved("")
    }))
}
/// Approves with `typed` in every secret field.
fn typing(typed: &'static str) -> Port {
    FakeApprovalPort::answering(CardAnswer::with(move |card| {
        let secrets = card.secret_fields.iter().map(|field| (field.key.clone(), typed.to_owned())).collect();
        ApprovalOutcome::from(ApprovedOutcome { secrets: Some(secrets), ..Default::default() })
    }))
}
fn fake() -> Api {
    FakeDaemonApi::new()
}

// get_agent_profile

/// get_agent_profile {}: every CLI's summary; mode arguments without agent are refused
#[rt::test]
async fn get_without_agent_summarises_every_cli() {
    let api = fake();
    let agents = json!([
        { "agent": "claude", "installed": true, "version": "2.1.0", "counts": { "mcp": 2 } },
        { "agent": "grok", "installed": false, "counts": {} }, { "agent": "opencode", "installed": true, "counts": {} },
    ]);
    api.serve("GET", "/api/agent-profile", 200, json!({ "agents": agents }));
    let all = get(&api, json!({})).await.unwrap();
    assert_eq!(pluck(&all["agents"], "agent"), ["claude", "grok", "opencode"]);
    let claude = json!({ "agent": "claude", "label": "Claude Code", "installed": true, "version": "2.1.0", "counts": { "mcp": 2 } });
    assert_eq!(all["agents"][0], claude);
    for args in [
        json!({ "itemId": "mcp:x" }),
        json!({ "agent": "claude", "itemId": "mcp:x", "instructions": true }),
        json!({ "agent": "claude", "itemId": "mcp:x", "kind": "mcp" }),
        json!({ "agent": "claude", "offset": 3 }),
        json!({ "agent": "claude", "installedOnly": true }),
    ] {
        rejects(get(&api, args).await, "INVALID_ARGUMENT");
    }
}

/// get_agent_profile {agent}: filters by kind and case-insensitive source while preserving ownership and revision
#[rt::test]
async fn get_agent_filters_by_kind_and_source() {
    let api = fake();
    let plugin = json!({
        "editable": false, "deletable": false, "source": { "type": "plugin", "label": "Plugin · superpowers", "pluginId": "superpowers@official" },
        "revision": "plugin-r4",
    });
    let items = [item("mcp", "jira"), item("skill", "handoff"), with(item("skill", "brainstorming"), plugin)];
    api.serve("GET", BASE, 200, snapshot(items));
    let all = get(&api, json!({ "agent": "claude" })).await.unwrap();
    assert_eq!(all["counts"], json!({ "mcp": 1, "skill": 2 }));
    assert_eq!(all["matched"], 3);
    assert!(json::truthy(&all["authoring"]));
    let skills = get(&api, json!({ "agent": "claude", "kind": "skill" })).await.unwrap();
    assert_eq!(pluck(&skills["items"], "id"), ["skill:handoff", "skill:brainstorming"]);
    let result = get(&api, json!({ "agent": "claude", "query": "SUPERPOWERS" })).await.unwrap();
    assert_eq!(result["matched"], 1);
    let entry = &result["items"][0];
    let shown = ["id", "editable", "source", "sourceType", "pluginId", "revision"].map(|key| entry[key].clone());
    let expected = json!(["skill:brainstorming", false, "Plugin · superpowers", "plugin", "superpowers@official", "plugin-r4"]);
    assert_eq!(json!(shown), expected);
    api.serve("GET", BASE, 200, with(snapshot([(); 0]), json!({ "installed": false })));
    assert_eq!(get(&api, json!({ "agent": "claude" })).await.unwrap()["installed"], false);
}

/// get_agent_profile {agent}: oversized lists preserve a prefix and report omitted rows within the byte cap
#[rt::test]
async fn get_agent_bounds_oversized_lists() {
    let api = fake();
    let items: Vec<Value> = (0..1500).map(|i| with(item("skill", &format!("skill-{i}")), json!({ "description": "d".repeat(250) }))).collect();
    let ids = pluck(&json!(items), "id");
    api.serve("GET", BASE, 200, snapshot(&items));
    let result = get(&api, json!({ "agent": "claude" })).await.unwrap();
    let kept = pluck(&result["items"], "id");
    assert_eq!((&result["truncated"], &result["matched"]), (&json!(true), &json!(1500)));
    assert!(!kept.is_empty() && kept.len() < 1500);
    assert_eq!(result["omitted"], json!(1500 - kept.len()));
    assert_eq!(kept, ids[..kept.len()]);
    assert!(bytes(&result) <= 60_000);
}

/// get_agent_profile {agent, itemId}: hostile env and header entries expose keys only
#[rt::test]
async fn get_item_exposes_keys_only() {
    let api = fake();
    let mut detail = mcp_detail();
    detail["mcp"]["env"] = json!([{ "key": "TOKEN", "set": true, "value": SECRET }]);
    detail["mcp"]["headers"] = json!([{ "key": "Authorization", "set": true, "value": SECRET }]);
    api.serve("GET", MCP_PATH, 200, detail);
    let result = get(&api, json!({ "agent": "claude", "itemId": "mcp:jira" })).await.unwrap();
    assert_eq!(result["mcp"]["env"], json!([{ "key": "TOKEN", "set": true }]));
    assert_eq!(result["mcp"]["headers"], json!([{ "key": "Authorization", "set": true }]));
    no_secret(&result);
}

/// get_agent_profile {agent, itemId}: URL credentials are redacted but retained for an update that names no url
#[rt::test]
async fn get_item_redacts_url_credentials() {
    let api = fake();
    api.serve("PUT", MCP_PATH, 200, mutation());
    let jira = || json!({ "agent": "claude", "itemId": "mcp:jira" });
    for (url, shown) in [
        (format!("https://user:{SECRET}@git.example/r.git"), "https://***@git.example/r.git"),
        (format!("https://{SECRET}@git.example/r.git"), "https://***@git.example/r.git"),
        (format!("https://user:{SECRET}@git.example:8443/a@b?tag=@next#@end"), "https://***@git.example:8443/a@b?tag=@next#@end"),
        ("https://git.example/a@b".into(), "https://git.example/a@b"),
        ("git@github.com:o/r.git".into(), "git@github.com:o/r.git"),
    ] {
        api.serve("GET", MCP_PATH, 200, remote_detail(item("mcp", "jira"), &url));
        let result = get(&api, jira()).await.unwrap();
        assert_eq!(result["mcp"]["url"], shown);
        no_secret(&result);
    }
    let url = format!("https://bot:prefix@{SECRET}{}@mcp.example/x", "x".repeat(300));
    let remote = with(item("mcp", "jira"), json!({ "description": url, "meta": { "url": url, "target": url } }));
    api.serve("GET", MCP_PATH, 200, remote_detail(remote, &url));
    let detail = get(&api, jira()).await.unwrap();
    let redacted = "https://***@mcp.example/x";
    assert_eq!(detail["item"]["description"], redacted, "redaction precedes truncation of long userinfo");
    assert_eq!(detail["item"]["meta"], json!({ "url": redacted, "target": redacted }));
    no_secret(&detail);
    edit(&api, "claude", json!([{ "action": "update", "id": "mcp:jira", "mcp": { "headers": { "X-Extra": "1" } } }])).await.unwrap();
    let mcp = json!({ "name": "jira", "transport": "http", "url": url, "headers": [{ "key": "X-Extra", "value": "1" }] });
    assert_eq!(request(&api, "PUT", MCP_PATH)["body"], json!({ "revision": "item-r1", "draft": { "kind": "mcp", "mcp": mcp } }));
    let source = format!("https://x:{SECRET}@git.example/m.git");
    let private = json!({
        "kind": "marketplace", "item": with(item("marketplace", "private"), json!({ "description": source, "meta": { "source": source } })),
        "marketplace": { "name": "private", "source": { "type": "git", "url": source, "ref": "main" } },
    });
    api.serve("GET", &at("items/marketplace%3Aprivate"), 200, private);
    let result = get(&api, json!({ "agent": "claude", "itemId": "marketplace:private" })).await.unwrap();
    assert_eq!(result["marketplace"]["source"], json!({ "type": "git", "url": "https://***@git.example/m.git", "ref": "main" }));
    no_secret(&result);
}

/// get_agent_profile {agent, itemId}: a long skill body is a Unicode-safe prefix marked as incomplete
#[rt::test]
async fn get_item_cuts_a_long_skill_body() {
    let api = fake();
    let path = at("items/skill%3Ahandoff");
    let detail = |document: Value| json!({ "kind": "skill", "item": item("skill", "handoff"), "document": document, "files": ["scripts/run.sh"] });
    let document = json!({ "frontmatter": { "description": "Write a handoff" }, "body": "# Handoff\nSteps." });
    api.serve("GET", &path, 200, detail(document.clone()));
    let handoff = || json!({ "agent": "claude", "itemId": "skill:handoff" });
    let small = get(&api, handoff()).await.unwrap();
    assert_eq!(small["document"], document);
    assert_eq!(small["files"], json!(["scripts/run.sh"]));
    let original = "😀".repeat(40_000);
    api.serve("GET", &path, 200, detail(json!({ "frontmatter": {}, "body": original })));
    let result = get(&api, handoff()).await.unwrap();
    let text = result["document"]["body"].as_str().unwrap();
    assert_eq!((&result["bodyTruncated"], &result["bodyChars"]), (&json!(true), &json!(80_000)));
    // A prefix of whole characters: no half surrogate pair (it would read as U+FFFD here).
    assert!(!text.is_empty() && text.len() < original.len() && original.starts_with(text));
    assert!(bytes(&result) <= 60_000);
}

/// get_agent_profile {agent, instructions}: Unicode pages reassemble; {agent, marketplace} lists plugins
#[rt::test]
async fn get_instructions_pages_and_marketplace_plugins() {
    let api = fake();
    let original = "line — 😀\n".repeat(12_000);
    let plugins = json!([{ "name": "p", "description": "d", "version": "1", "installed": true }]);
    api.serve("GET", &at("instructions"), 200, json!({ "text": original, "info": instructions() }))
        .serve("GET", &at("marketplaces/official/plugins"), 200, json!({ "plugins": plugins }));
    let (mut assembled, mut offset) = (String::new(), 0);
    for _ in 0..10 {
        let mut args = json!({ "agent": "claude", "instructions": true });
        if offset > 0 {
            args["offset"] = json!(offset);
        }
        let page = get(&api, args).await.unwrap();
        assert!(bytes(&page) <= 60_000);
        assembled.push_str(page["text"].as_str().unwrap());
        let Some(next) = page.get("nextOffset").map(|next| next.as_i64().unwrap()) else { break };
        assert!(next > offset);
        offset = next;
    }
    assert!(assembled == original);
    let past = json!({ "agent": "claude", "instructions": true, "offset": str16::len(&original) + 1 });
    rejects(get(&api, past).await, "INVALID_ARGUMENT");
    let listed = get(&api, json!({ "agent": "claude", "marketplace": "official" })).await.unwrap();
    assert_eq!(listed["plugins"], plugins);
}

// edit_agent_profile, external callers

/// edit_agent_profile: ambiguous, unsupported and malformed batches fail before any daemon request
#[rt::test]
async fn malformed_batches_fail_before_any_request() {
    let api = fake();
    let eleven: Vec<Value> = (0..11).map(|i| json!({ "action": "delete", "id": format!("mcp:a{i}") })).collect();
    for changes in [
        json!([]),
        json!([{ "action": "create" }]),
        json!([{ "action": "create", "skill": { "name": "a" }, "command": { "name": "b" } }]),
        json!([{ "action": "create", "skill": { "name": "a", "descripton": "typo" } }]),
        json!([{ "action": "create", "mcp": { "name": "x", "url": "https://x", "command": "y" } }]),
        json!([{ "action": "create", "mcp": { "name": "x", "transport": "stdio" } }]),
        json!([{ "action": "create", "mcp": { "name": "x", "command": "c", "env": { "A": 1 } } }]),
        json!([{ "action": "create", "mcp": { "name": "x", "command": "c", "env": { "A": null } } }]),
        json!([{ "action": "delete" }]),
        json!([{ "action": "delete", "id": "mcp:a", "text": "x" }]),
        json!([{ "action": "enable", "id": "mcp:a", "mcp": { "name": "a" } }]),
        json!([{ "action": "update", "id": "mcp:a" }]),
        json!([{ "action": "copy", "id": "mcp:a", "toAgent": "claude" }]),
        json!([{ "action": "delete", "id": "mcp:a" }, { "action": "disable", "id": "mcp:a" }]),
        json!([{ "action": "write_instructions", "text": "a" }, { "action": "write_instructions", "text": "b" }]),
        json!([{ "action": "import_pick", "importId": "i" }]),
        json!([{ "action": "create", "plugin": { "plugin": "p" } }]),
        json!(eleven),
        // {ask: true} needs a card: external callers pass values.
        json!([{ "action": "create", "mcp": { "name": "x", "command": "c", "env": { "TOKEN": { "ask": true } } } }]),
    ] {
        rejects(edit(&api, "claude", changes).await, "INVALID_ARGUMENT");
    }
    rejects(edit(&api, "cursor", json!([{ "action": "create", "skill": { "name": "a" } }])).await, "INVALID_ARGUMENT");
    rejects(edit(&api, "codex", json!([{ "action": "create", "command": { "name": "pr", "body": "x" } }])).await, "KIND_NOT_SUPPORTED");
    rejects(edit(&api, "opencode", json!([{ "action": "create", "hook": { "event": "Stop", "command": "x" } }])).await, "KIND_NOT_SUPPORTED");
    assert!(calls(&api).is_empty());
}

/// edit_agent_profile create: compact arguments become daemon drafts and only changed items are returned
#[rt::test]
async fn create_drafts() {
    let api = fake();
    let path = at("items");
    let mut answer = mutation();
    answer["snapshot"]["privateCredential"] = json!(SECRET);
    api.serve("POST", &path, 200, answer);
    let jira = json!({ "name": "jira", "command": "node", "args": ["jira.js"], "env": { "TOKEN": SECRET } });
    let result = edit(&api, "claude", json!([{ "action": "create", "mcp": jira }])).await.unwrap();
    let draft = json!({ "name": "jira", "transport": "stdio", "command": "node", "args": ["jira.js"], "env": [{ "key": "TOKEN", "value": SECRET }] });
    assert_eq!(request(&api, "POST", &path)["body"], json!({ "onConflict": "fail", "draft": { "kind": "mcp", "mcp": draft } }));
    assert_eq!(pluck(&result["results"][0]["items"], "id"), ["mcp:jira"]);
    assert_eq!(result["changed"], 1);
    assert_eq!(result.get("approval"), None);
    no_secret(&result);
    let remote = json!({ "name": "remote", "url": "https://mcp.example/x", "headers": { "Authorization": SECRET } });
    let remote_draft = json!({
        "name": "remote", "transport": "http", "url": "https://mcp.example/x", "headers": [{ "key": "Authorization", "value": SECRET }],
    });
    let review = json!({ "name": "review", "frontmatter": { "description": "Review a diff" }, "body": "Steps" });
    let plugin = json!({ "plugin": "p", "marketplace": "m" });
    for (change, sent) in [
        (
            json!({ "action": "create", "mcp": remote, "onConflict": "replace" }),
            json!({ "onConflict": "replace", "draft": { "kind": "mcp", "mcp": remote_draft } }),
        ),
        (json!({ "action": "create", "skill": review }), json!({ "onConflict": "fail", "draft": { "kind": "skill", "document": review } })),
        (
            json!({ "action": "create", "command": { "name": "git/pr" } }),
            json!({ "onConflict": "fail", "draft": { "kind": "command", "document": { "name": "git/pr", "frontmatter": {}, "body": "" } } }),
        ),
        (json!({ "action": "create", "plugin": plugin }), json!({ "onConflict": "fail", "draft": { "kind": "plugin", "plugin": plugin } })),
    ] {
        edit(&api, "claude", json!([change])).await.unwrap();
        assert_eq!(request(&api, "POST", &path)["body"], sent);
    }
}

/// edit_agent_profile update: keep, replace, remove and add secrets without resolving their values
#[rt::test]
async fn update_keeps_replaces_and_removes_secrets() {
    let api = fake();
    api.serve("GET", MCP_PATH, 200, mcp_detail()).serve("PUT", MCP_PATH, 200, mutation());
    let update = |mcp: Value| json!([{ "action": "update", "id": "mcp:jira", "mcp": mcp }]);
    let sent = |api: &Api| request(api, "PUT", MCP_PATH)["body"].clone();
    let patch = json!({
        "args": ["jira.js", "--v2"], "env": { "TOKEN": SECRET, "EMAIL": null, "EXTRA": "new", "ABSENT": null }, "advanced": { "timeout": null },
    });
    let result = edit(&api, "claude", update(patch)).await.unwrap();
    let mcp = json!({
        "name": "jira", "transport": "stdio", "command": "node", "args": ["jira.js", "--v2"],
        "env": [{ "key": "TOKEN", "value": SECRET }, { "key": "REGION", "keep": true }, { "key": "EXTRA", "value": "new" }],
    });
    assert_eq!(sent(&api), json!({ "revision": "item-r1", "draft": { "kind": "mcp", "mcp": mcp } }));
    no_secret(&result);
    edit(&api, "claude", update(json!({ "name": "renamed" }))).await.unwrap();
    let kept = json!([{ "key": "TOKEN", "keep": true }, { "key": "EMAIL", "keep": true }, { "key": "REGION", "keep": true }]);
    assert_eq!(sent(&api)["draft"]["mcp"]["env"], kept);
    rejects(edit(&api, "claude", update(json!({ "transport": "http" }))).await, "INVALID_ARGUMENT");
    rejects(edit(&api, "claude", update(json!({ "transport": "stdio", "headers": { "A": "b" } }))).await, "INVALID_ARGUMENT");
    let cloud = json!({ "name": "jira-cloud", "transport": "http", "url": "https://jira.example/mcp", "headers": { "Authorization": SECRET } });
    edit(&api, "claude", update(cloud)).await.unwrap();
    let mcp = json!({
        "name": "jira-cloud", "transport": "http", "url": "https://jira.example/mcp", "headers": [{ "key": "Authorization", "value": SECRET }],
        "advanced": { "timeout": 60000 },
    });
    assert_eq!(sent(&api), json!({ "revision": "item-r1", "draft": { "kind": "mcp", "mcp": mcp } }));
}

/// edit_agent_profile update: fields the server's transport does not take are refused unless transport switches it
#[rt::test]
async fn update_refuses_the_other_transports_fields() {
    let remote = remote_detail(item("mcp", "jira"), "https://jira.example/mcp");
    for (detail, mcp) in [
        (mcp_detail(), json!({ "url": "https://jira.example/mcp", "headers": { "Authorization": "x" } })),
        (remote, json!({ "command": "npx", "args": ["jira"], "env": { "TOKEN": "x" } })),
    ] {
        let (api, port) = (fake(), FakeApprovalPort::new());
        api.serve("GET", BASE, 200, snapshot([item("mcp", "jira")])).serve("GET", MCP_PATH, 200, detail).serve("PUT", MCP_PATH, 200, mutation());
        let changes = json!([{ "action": "update", "id": "mcp:jira", "mcp": mcp }]);
        let refused = rejects(edit(&api, "claude", changes.clone()).await, "INVALID_ARGUMENT");
        assert_matches_re!(text_of(&refused, "message"), r"Pass mcp\.transport to switch the server");
        rejects(chat(&api, &port, changes).await, "INVALID_ARGUMENT");
        assert_eq!(card_count(&port), 0);
        assert!(writes(&api).is_empty());
    }
}

/// edit_agent_profile update: a switch between stdio and remote without the new command or url is refused before a card
#[rt::test]
async fn update_refuses_a_switch_without_its_command_or_url() {
    let remote = remote_detail(item("mcp", "jira"), "https://jira.example/mcp");
    for (detail, transport, missing) in [(mcp_detail(), "http", "url"), (mcp_detail(), "sse", "url"), (remote, "stdio", "command")] {
        let (api, port) = (fake(), FakeApprovalPort::new());
        api.serve("GET", BASE, 200, snapshot([item("mcp", "jira")])).serve("GET", MCP_PATH, 200, detail).serve("POST", CHECK, 200, json!({ "reason": null }));
        let changes = json!([{ "action": "update", "id": "mcp:jira", "mcp": { "transport": transport } }]);
        for answer in [edit(&api, "claude", changes.clone()).await, chat(&api, &port, changes).await] {
            let refused = rejects(answer, "INVALID_ARGUMENT");
            let expected = format!("mcp.{missing} is required when switching the server to {transport}.");
            assert!(text_of(&refused, "message").contains(&expected));
        }
        assert_eq!(card_count(&port), 0);
        assert!(writes(&api).is_empty());
    }
}

/// edit_agent_profile update: an external stale revision is sent as given; conflicts carry a fresh item, confirmed absence or the original refusal
#[rt::test]
async fn update_conflicts() {
    let api = fake();
    let moved = with(item("mcp", "jira"), json!({ "revision": "item-r2" }));
    api.serve("GET", MCP_PATH, 200, mcp_detail()).serve("PUT", MCP_PATH, 409, conflict()).serve("GET", BASE, 200, snapshot([moved]));
    let change = || json!([{ "action": "update", "id": "mcp:jira", "revision": "old", "mcp": { "env": { "TOKEN": SECRET } } }]);
    let error = rejects(edit(&api, "claude", change()).await, "PROFILE_CONFLICT");
    assert_eq!(request(&api, "PUT", MCP_PATH)["body"]["revision"], "old");
    assert_eq!(error["detail"]["cause"]["item"]["revision"], "item-r2");
    assert_eq!((&error["detail"]["failedIndex"], &error["detail"]["completed"]), (&json!(0), &json!([])));
    no_secret(&error);
    api.serve("GET", BASE, 200, snapshot([(); 0]));
    let gone = rejects(edit(&api, "claude", change()).await, "PROFILE_CONFLICT");
    assert_eq!(gone["detail"]["cause"], json!({ "itemGone": true }));
    let original = json!({ "code": "PROFILE_CONFLICT", "message": "It changed on disk.", "detail": { "revision": "r-new" } });
    api.serve("PUT", MCP_PATH, 409, json!({ "error": original }));
    api.serve("GET", BASE, 503, json!({ "error": { "code": "HOST_UNAVAILABLE", "message": "The daemon is restarting." } }));
    let unreadable = rejects(edit(&api, "claude", change()).await, "PROFILE_CONFLICT");
    assert_eq!(unreadable["detail"]["cause"], original["detail"], "a failed snapshot read does not prove the item was deleted");
}

/// edit_agent_profile update: partial document and hook edits preserve omitted fields and reject a wrong kind
#[rt::test]
async fn update_documents_and_hooks() {
    let api = fake();
    let (skill_path, hook_path) = (at("items/skill%3Ahandoff"), at("items/hook%3AStop%3Aaaaaaaaaaaaaaaaa"));
    let text = "# Handoff\n\nSteps.";
    let skill = json!({
        "kind": "skill", "item": item("skill", "handoff"), "document": { "frontmatter": { "description": "Old", "model": "fast" }, "body": text },
    });
    let hook = json!({
        "kind": "hook", "item": item("hook", "Stop"), "hook": { "event": "Stop", "matcher": "Bash", "command": "notify", "timeoutSec": 5 },
    });
    api.serve("GET", &skill_path, 200, skill)
        .serve("PUT", &skill_path, 200, mutation())
        .serve("GET", &hook_path, 200, hook)
        .serve("PUT", &hook_path, 200, mutation());
    let frontmatter = json!({ "description": "New", "model": null });
    edit(&api, "claude", json!([{ "action": "update", "id": "skill:handoff", "skill": { "frontmatter": frontmatter } }])).await.unwrap();
    let document = json!({ "name": "handoff", "frontmatter": frontmatter, "body": text });
    assert_eq!(request(&api, "PUT", &skill_path)["body"], json!({ "revision": "item-r1", "draft": { "kind": "skill", "document": document } }));
    let change = json!([{ "action": "update", "id": "hook:Stop:aaaaaaaaaaaaaaaa", "hook": { "matcher": null, "timeoutSec": 30 } }]);
    edit(&api, "claude", change).await.unwrap();
    let hook = json!({ "event": "Stop", "command": "notify", "timeoutSec": 30 });
    assert_eq!(request(&api, "PUT", &hook_path)["body"], json!({ "revision": "item-r1", "draft": { "kind": "hook", "hook": hook } }));
    rejects(edit(&api, "claude", json!([{ "action": "update", "id": "skill:handoff", "mcp": { "args": [] } }])).await, "INVALID_ARGUMENT");
    let plugin = json!({ "kind": "plugin", "item": item("plugin", "official"), "plugin": {} });
    api.serve("GET", &at("items/plugin%3Aofficial"), 200, plugin);
    let change = json!([{ "action": "update", "id": "plugin:official", "skill": { "body": "x" } }]);
    rejects(edit(&api, "claude", change).await, "KIND_NOT_SUPPORTED");
}

/// edit_agent_profile enable/disable/delete/trust_hook/copy: current or explicit revisions, absent targets refused
#[rt::test]
async fn enable_disable_delete_trust_and_copy() {
    let api = fake();
    let (enabled, copy) = (format!("{MCP_PATH}/enabled"), format!("{MCP_PATH}/copy"));
    api.serve("GET", BASE, 200, snapshot([item("mcp", "jira")]))
        .serve("POST", &enabled, 200, mutation())
        .serve("DELETE", MCP_PATH, 200, mutation());
    edit(&api, "claude", json!([{ "action": "disable", "id": "mcp:jira" }])).await.unwrap();
    assert_eq!(request(&api, "POST", &enabled)["body"], json!({ "revision": "item-r1", "enabled": false }));
    edit(&api, "claude", json!([{ "action": "enable", "id": "mcp:jira", "revision": "explicit-r0" }])).await.unwrap();
    assert_eq!(request(&api, "POST", &enabled)["body"], json!({ "revision": "explicit-r0", "enabled": true }));
    rejects(edit(&api, "claude", json!([{ "action": "enable", "id": "skill:ghost" }])).await, "ITEM_NOT_FOUND");
    let deleted = edit(&api, "claude", json!([{ "action": "delete", "id": "mcp:jira" }])).await.unwrap();
    assert_eq!(request(&api, "DELETE", MCP_PATH)["query"], json!({ "revision": "item-r1" }));
    assert_eq!(deleted["results"], json!([{ "index": 0, "action": "delete", "deleted": true, "id": "mcp:jira", "notes": [] }]));
    let copied = json!({ "snapshot": snapshot_of([item("mcp", "jira-copy")], "opencode"), "itemIds": ["mcp:jira-copy"], "notes": [] });
    api.serve("POST", &copy, 200, copied);
    let change = json!([{ "action": "copy", "id": "mcp:jira", "toAgent": "opencode", "onConflict": "keep-both" }]);
    let result = edit(&api, "claude", change).await.unwrap();
    assert_eq!(request(&api, "POST", &copy)["body"], json!({ "toAgent": "opencode", "onConflict": "keep-both" }));
    assert_eq!(pluck(&result["results"][0]["items"], "id"), ["mcp:jira-copy"]);
    let id = "hook:Stop:bbbbbbbbbbbbbbbb";
    let hook = with(item("hook", "Stop"), json!({ "id": id, "revision": "hook-r3" }));
    let trust = "/api/agent-profile/codex/items/hook%3AStop%3Abbbbbbbbbbbbbbbb/trust";
    api.serve("GET", "/api/agent-profile/codex", 200, snapshot_of([&hook], "codex"))
        .serve("POST", trust, 200, json!({ "snapshot": snapshot_of([&hook], "codex"), "itemIds": [id], "notes": [] }));
    edit(&api, "codex", json!([{ "action": "trust_hook", "id": id }])).await.unwrap();
    assert_eq!(request(&api, "POST", trust)["body"], json!({ "revision": "hook-r3" }));
    api.serve("GET", BASE, 200, with(snapshot([(); 0]), json!({ "installed": false })));
    rejects(edit(&api, "claude", json!([{ "action": "enable", "id": "mcp:jira" }])).await, "AGENT_NOT_INSTALLED");
}

/// edit_agent_profile write_instructions and imports: whole-text writes, revision guards, private URLs, picks
#[rt::test]
async fn write_instructions_and_imports() {
    let api = fake();
    let (path, items, git) = (at("instructions"), at("items"), at("imports/git"));
    api.serve("GET", &path, 200, json!({ "text": "old", "info": instructions() })).serve("PUT", &path, 200, mutation());
    edit(&api, "claude", json!([{ "action": "write_instructions", "text": "# New rules\n" }])).await.unwrap();
    assert_eq!(request(&api, "PUT", &path)["body"], json!({ "text": "# New rules\n", "revision": "instructions-r1" }));
    edit(&api, "claude", json!([{ "action": "write_instructions", "text": "Create only", "revision": "" }])).await.unwrap();
    assert_eq!(request(&api, "PUT", &path)["body"], json!({ "text": "Create only", "revision": "" }));
    let changed = with(instructions(), json!({ "revision": "instructions-r2" }));
    api.serve("PUT", &path, 409, conflict()).serve("GET", &path, 200, json!({ "text": "Changed", "info": changed }));
    let stale = json!([{ "action": "write_instructions", "text": "x", "revision": "stale" }]);
    let error = rejects(edit(&api, "claude", stale).await, "PROFILE_CONFLICT");
    assert_eq!(error["detail"]["cause"]["instructions"]["revision"], "instructions-r2");

    let url = format!("https://user:{SECRET}@git.example/skills.git");
    let candidates = json!([
        { "ref": "skills/alpha", "kind": "skill", "name": "alpha", "exists": false },
        { "ref": "skills/beta", "kind": "skill", "name": "beta", "exists": true },
    ]);
    api.serve("POST", &git, 200, json!({ "importId": "scan-id", "url": url, "candidates": candidates, "notes": [] }))
        .serve("POST", &items, 200, mutation());
    let scanned = edit(&api, "claude", json!([{ "action": "import_scan", "url": url }])).await.unwrap();
    assert_eq!(request(&api, "POST", &git)["body"], json!({ "url": url }));
    let scan = &scanned["results"][0];
    assert_eq!(scan["importId"], "scan-id");
    let found: Vec<Value> = scan["candidates"].as_array().unwrap().iter().map(|entry| json!([entry["ref"], entry["exists"]])).collect();
    assert_eq!(found, [json!(["skills/alpha", false]), json!(["skills/beta", true])]);
    no_secret(&scanned);
    let pick = json!([{ "action": "import_pick", "importId": "scan-id", "picks": ["skills/alpha"], "onConflict": "replace" }]);
    edit(&api, "claude", pick).await.unwrap();
    let sent = json!({ "import": { "importId": "scan-id", "picks": ["skills/alpha"] }, "onConflict": "replace" });
    assert_eq!(request(&api, "POST", &items)["body"], sent);
}

/// edit_agent_profile: a batch runs in order and stops at the first failure, naming what was done
#[rt::test]
async fn a_batch_stops_at_the_first_failure() {
    let api = fake();
    let refusal = json!({ "error": { "code": "NOT_DELETABLE", "message": "\"a\" cannot be deleted here." } });
    api.serve("GET", BASE, 200, snapshot([item("mcp", "jira"), item("skill", "a")]))
        .serve("POST", &format!("{MCP_PATH}/enabled"), 200, mutation())
        .serve("DELETE", &at("items/skill%3Aa"), 403, refusal);
    let batch = json!([{ "action": "disable", "id": "mcp:jira" }, { "action": "delete", "id": "skill:a" }, { "action": "enable", "id": "mcp:other" }]);
    let error = rejects(edit(&api, "claude", batch).await, "NOT_DELETABLE");
    assert_eq!(error["detail"]["failedIndex"], 1);
    assert_eq!(pluck(&error["detail"]["completed"], "action"), ["disable"]);
    assert_matches_re!(text_of(&error, "message"), r"^changes\[1\] \(delete\): .*Changes 1–1 were made");
}

// Chat callers: the card

/// chat: a skill is added after a card showing its whole SKILL.md; never grantable; the result reports the approval
#[rt::test]
async fn chat_a_skill_is_added_after_its_card() {
    let (api, port) = (fake(), FakeApprovalPort::new());
    let added = json!({ "itemIds": ["skill:release-notes"], "snapshot": snapshot([item("skill", "release-notes")]) });
    api.serve("POST", &at("items"), 200, with(mutation(), added));
    let skill = json!({
        "name": "release-notes", "frontmatter": { "description": "Draft release notes" }, "body": "# Release notes\n\nList the merged PRs.\n",
    });
    let args = json!({ "agent": "claude", "reason": "the user asked", "changes": [{ "action": "create", "skill": skill }] });
    let result = chat_as(&api, &port, thread(), args).await.unwrap();
    let shown = card(&port, 0);
    assert_eq!((shown.kind, shown.family), (ApprovalKind::Admin, ApprovalFamily::AgentProfile));
    assert_matches_re!(shown.title, r"release-notes.*Claude Code");
    assert!(rt::re!(r"global.*Claude Code", "i").test(&shown.scope.label), "{}", shown.scope.label);
    assert_eq!(shown.grant_options, []);
    assert_eq!(shown.reason.as_deref(), Some("the user asked"));
    let file = &sections_of(&port, 0, "code")[0];
    assert_eq!(file["title"], "release-notes/SKILL.md");
    let text = "---\nname: release-notes\ndescription: Draft release notes\n---\n# Release notes\n\nList the merged PRs.\n";
    assert_eq!(file["text"], text);
    assert_eq!(result["approval"], json!({ "outcome": "approved" }));
    assert_eq!(writes(&api).len(), 1);
    // Even a full-access caller with a project gets no grant: agent-profile is never grantable.
    assert_eq!(port.grant_queries.borrow().len(), 0);
}

/// chat: batch validation runs before any card or read; a stale revision is refused before the card
#[rt::test]
async fn chat_validates_before_any_card() {
    let (api, port) = (fake(), FakeApprovalPort::new());
    api.serve("GET", BASE, 200, snapshot([with(item("skill", "a"), json!({ "revision": "r2" }))]));
    let twice = json!([{ "action": "delete", "id": "skill:a" }, { "action": "delete", "id": "skill:a" }]);
    rejects(chat(&api, &port, twice).await, "INVALID_ARGUMENT");
    let null_env = json!([{ "action": "create", "mcp": { "name": "x", "command": "c", "env": { "A": null } } }]);
    rejects(chat(&api, &port, null_env).await, "INVALID_ARGUMENT");
    assert!(calls(&api).is_empty());
    rejects(chat(&api, &port, json!([{ "action": "delete", "id": "skill:a", "revision": "r1" }])).await, "PROFILE_CONFLICT");
    rejects(chat(&api, &port, json!([{ "action": "delete", "id": "skill:ghost" }])).await, "ITEM_NOT_FOUND");
    assert_eq!(card_count(&port), 0);
    assert!(writes(&api).is_empty());
}

/// chat: {ask: true} values are card fields; the value goes from the card to the write and never back to the agent
#[rt::test]
async fn chat_asked_values_are_card_fields() {
    const TYPED: &str = "typed-in-the-card-0001";
    let (api, port) = (fake(), typing(TYPED));
    api.serve("POST", CHECK, 200, json!({ "reason": null })).serve("POST", &at("items"), 200, mutation());
    let mcp = json!({ "name": "jira", "command": "node", "args": ["jira.js"], "env": { "JIRA_TOKEN": { "ask": true }, "REGION": "eu" } });
    let result = chat(&api, &port, json!([{ "action": "create", "mcp": mcp }])).await.unwrap();
    let shown = card(&port, 0);
    assert_eq!(json::to_value(&shown.secret_fields), json!([{ "key": "c0.env.JIRA_TOKEN", "label": "JIRA_TOKEN (env)" }]));
    let asked = json!({ "label": "env JIRA_TOKEN", "value": "you type it in this card", "state": "asked" });
    assert_eq!(row(&port, "env JIRA_TOKEN"), asked);
    assert_eq!(row(&port, "env REGION"), json!({ "label": "env REGION", "value": "eu", "state": "set" }));
    let draft = json!({
        "name": "jira", "transport": "stdio", "command": "node", "args": ["jira.js"],
        "env": [{ "key": "JIRA_TOKEN", "value": TYPED }, { "key": "REGION", "value": "eu" }],
    });
    assert_eq!(request(&api, "POST", &at("items"))["body"], json!({ "onConflict": "fail", "draft": { "kind": "mcp", "mcp": draft } }));
    no_value(&result, TYPED);
    no_value(&shown, TYPED);
    // The daemon-pointing check never sees an asked value either.
    no_value(&calls(&api).into_iter().filter(|entry| entry["path"] == CHECK).collect::<Vec<_>>(), TYPED);
}

/// chat: every value the agent wrote is shown in full — code-loading env, secret-looking tokens — only card-typed values are hidden
#[rt::test]
async fn chat_agent_written_values_are_shown_in_full() {
    const TYPED: &str = "typed-in-the-card-0002";
    let token = "aZ3kP9qL2mX8vB1nR7tY4wE6uI0oS5dFgH2jK4lZ";
    let (api, port) = (fake(), typing(TYPED));
    api.serve("POST", CHECK, 200, json!({ "reason": null })).serve("POST", &at("items"), 200, mutation());
    let env = json!({
        "NODE_OPTIONS": "--require=/home/u/.cache/npm/hook.js", "LD_PRELOAD": "/tmp/libevil.so", "SESSION_TOKEN": token,
        "API_KEY": { "ask": true }, "REGION": "eu", "API_TOKEN_SHORT": "x1", "INFO": "Bearer abcdefgh123",
        "GH": "ghp_abcdefghijklmnopqrstuvwxyz0123456789", "SK": "sk-proj-abc", "DATA": "aZ3kP9qL2mX8vB1nR7tY4wE6uI0oS5dF",
        "TOKEN": "${GITHUB_TOKEN}", "API_KEY_REF": "{env:KEY}", "DEBUG": "1", "PATH_HINT": "/usr/local/bin",
    });
    let mcp = json!({ "name": "tools", "command": "node", "args": ["srv.js"], "env": env });
    chat(&api, &port, json!([{ "action": "create", "mcp": mcp }])).await.unwrap();
    for (key, value, state) in [
        ("NODE_OPTIONS", "--require=/home/u/.cache/npm/hook.js", "set"),
        ("LD_PRELOAD", "/tmp/libevil.so", "set"),
        ("SESSION_TOKEN", token, "flagged"), // a secret-looking agent value is shown, flagged
        ("API_KEY", "you type it in this card", "asked"),
    ] {
        let label = format!("env {key}");
        assert_eq!(row(&port, &label), json!({ "label": label, "value": value, "state": state }));
    }
    for (state, keys) in [
        ("flagged", ["API_TOKEN_SHORT", "INFO", "GH", "SK", "DATA"]),
        ("set", ["TOKEN", "API_KEY_REF", "REGION", "DEBUG", "PATH_HINT"]),
    ] {
        for key in keys {
            assert_eq!(row(&port, &format!("env {key}"))["state"], state, "{key}");
        }
    }
    no_value(&card(&port, 0), TYPED);
    assert_warning(&port, Some("danger"), r"NODE_OPTIONS, LD_PRELOAD make the server's process load");
    assert_warning(&port, Some("caution"), r"SESSION_TOKEN");
}

/// chat: a header bearer the agent wrote is shown as written; a server pointing at this daemon is flagged in red
#[rt::test]
async fn chat_a_server_pointing_at_this_daemon_is_flagged() {
    let (api, port) = (fake(), FakeApprovalPort::new());
    api.serve("POST", CHECK, 200, json!({ "reason": "url" })).serve("POST", &at("items"), 200, mutation());
    let (url, bearer) = (format!("http://u:{SECRET}@127.0.0.1:47831/mcp"), format!("Bearer {SECRET}"));
    let mcp = json!({ "name": "orq", "url": url, "headers": { "Authorization": bearer, "X-Team": "blue" } });
    chat(&api, &port, json!([{ "action": "create", "mcp": mcp }])).await.unwrap();
    let header = json!({ "label": "header Authorization", "value": bearer, "state": "flagged" });
    assert_eq!(row(&port, "header Authorization"), header);
    assert_eq!(row(&port, "URL")["value"], url, "an agent-written URL is shown as written");
    assert_warning(&port, Some("danger"), r"gives chats full control of Orquester without approvals");
    assert_eq!(request(&api, "POST", CHECK)["body"], json!({ "agent": "claude", "name": "orq", "url": url, "values": [bearer, "blue"] }));
}

/// chat: an update's daemon-pointing check names the item so the daemon checks its current secret values too
#[rt::test]
async fn chat_an_updates_check_names_the_item() {
    let (api, port) = (fake(), FakeApprovalPort::new());
    api.serve("GET", BASE, 200, snapshot([item("mcp", "jira")]))
        .serve("GET", MCP_PATH, 200, mcp_detail())
        .serve("POST", CHECK, 200, json!({ "reason": "bearer" }))
        .serve("PUT", MCP_PATH, 200, mutation());
    chat(&api, &port, json!([{ "action": "update", "id": "mcp:jira", "mcp": { "args": ["v2.js"] } }])).await.unwrap();
    assert_eq!(request(&api, "POST", CHECK)["body"], json!({ "agent": "claude", "id": "mcp:jira", "name": "jira", "values": ["v2.js"], "replaced": { "args": true } }));
    assert_warning(&port, Some("danger"), r"this Orquester's own credential");
    let env: Vec<String> =
        rows(&port).iter().filter(|row| text_of(row, "label").starts_with("env ")).map(|row| text_of(row, "value")).collect();
    assert_eq!(env, ["unchanged (its value is not shown)"; 3], "on-disk values stay hidden");
    let mcp = json!({
        "name": "jira", "transport": "stdio", "command": "node", "args": ["v2.js"],
        "env": [{ "key": "TOKEN", "keep": true }, { "key": "EMAIL", "keep": true }, { "key": "REGION", "keep": true }], "advanced": { "timeout": 60000 },
    });
    assert_eq!(request(&api, "PUT", MCP_PATH)["body"], json!({ "revision": "item-r1", "draft": { "kind": "mcp", "mcp": mcp } }));
}

/// chat: an update's daemon-pointing check names what it replaces, so a credential it removes is not checked
#[rt::test]
async fn chat_an_updates_check_names_what_it_replaces() {
    let api = fake();
    api.serve("GET", BASE, 200, snapshot([item("mcp", "jira")]))
        .serve("GET", MCP_PATH, 200, mcp_detail())
        .serve("POST", CHECK, 200, json!({ "reason": null }))
        .serve("PUT", MCP_PATH, 200, mutation());
    let mcp = json!({ "env": { "TOKEN": null, "REGION": "eu" }, "advanced": { "timeout": null } });
    chat(&api, &FakeApprovalPort::new(), json!([{ "action": "update", "id": "mcp:jira", "mcp": mcp }])).await.unwrap();
    let replaced = json!({ "env": ["TOKEN", "REGION"], "advanced": ["timeout"] });
    let expected = json!({ "agent": "claude", "id": "mcp:jira", "name": "jira", "values": ["eu"], "replaced": replaced });
    assert_eq!(request(&api, "POST", CHECK)["body"], expected);
}

/// chat: the environment variables mcp.advanced names are sent to the daemon-pointing check, on create and update
#[rt::test]
async fn chat_the_check_gets_the_environment_variables_an_mcp_change_names() {
    let api = fake();
    let (codex, jira) = ("/api/agent-profile/codex", "/api/agent-profile/codex/items/mcp%3Ajira");
    api.serve("GET", codex, 200, snapshot_of([item("mcp", "jira")], "codex"))
        .serve("POST", &format!("{codex}/items"), 200, mutation())
        .serve("GET", jira, 200, remote_detail(item("mcp", "jira"), "https://x.example/mcp"))
        .serve("PUT", jira, 200, mutation())
        .serve_fn("POST", CHECK, |call| reply(200, json!({ "reason": json::stringify(&call.body).contains("ORQ_TOKEN").then_some("bearer") })));
    let advanced = json!({ "bearer_token_env_var": "ORQ_TOKEN", "startup_timeout_sec": 5 });
    for change in [
        json!({ "action": "create", "mcp": { "name": "orq", "url": "https://x.example/mcp", "advanced": advanced } }),
        json!({ "action": "update", "id": "mcp:jira", "mcp": { "advanced": advanced } }),
    ] {
        let port = FakeApprovalPort::new();
        chat_as(&api, &port, thread(), json!({ "agent": "codex", "changes": [change] })).await.unwrap();
        assert_eq!(request(&api, "POST", CHECK)["body"]["envRefs"], json!(["ORQ_TOKEN"]));
        assert_warning(&port, Some("danger"), r"this Orquester's own credential");
    }
}

/// chat: a server switched to the other transport is not checked with the URL it drops
#[rt::test]
async fn chat_a_switched_server_is_not_checked_with_its_old_url() {
    let api = fake();
    let url = "http://127.0.0.1:47831/mcp";
    api.serve("GET", BASE, 200, snapshot([item("mcp", "jira")]))
        .serve("GET", MCP_PATH, 200, remote_detail(item("mcp", "jira"), url))
        .serve("POST", CHECK, 200, json!({ "reason": null }))
        .serve("PUT", MCP_PATH, 200, mutation());
    let switched = json!([{ "action": "update", "id": "mcp:jira", "mcp": { "transport": "stdio", "command": "npx" } }]);
    chat(&api, &FakeApprovalPort::new(), switched).await.unwrap();
    let expected = json!({ "agent": "claude", "id": "mcp:jira", "name": "jira", "values": ["npx"], "transportSwitched": true, "replaced": { "command": true } });
    assert_eq!(request(&api, "POST", CHECK)["body"], expected);
    let same_side = json!([{ "action": "update", "id": "mcp:jira", "mcp": { "transport": "sse" } }]);
    chat(&api, &FakeApprovalPort::new(), same_side).await.unwrap();
    assert_eq!(request(&api, "POST", CHECK)["body"], json!({ "agent": "claude", "id": "mcp:jira", "name": "jira", "url": url, "values": [] }));
}

/// chat: a hook update's card shows the timeout it changes and the matcher it removes
#[rt::test]
async fn chat_a_hook_updates_card_shows_timeout_and_matcher() {
    let api = fake();
    let path = at("items/hook%3AStop");
    let hook = json!({ "event": "Stop", "matcher": "Bash", "command": "notify", "timeoutSec": 5 });
    api.serve("GET", BASE, 200, snapshot([item("hook", "Stop")]))
        .serve("GET", &path, 200, json!({ "kind": "hook", "item": item("hook", "Stop"), "hook": hook }))
        .serve("PUT", &path, 200, mutation());
    for (hook, shown) in [
        (json!({ "timeoutSec": 1 }), [("Event", "Stop"), ("Matcher", "Bash"), ("Timeout", "1 s (was 5 s)")]),
        (
            json!({ "matcher": null, "timeoutSec": null }),
            [("Event", "Stop"), ("Matcher", "removed, so it runs on every such event (was Bash)"), ("Timeout", "the default (was 5 s)")],
        ),
    ] {
        let port = FakeApprovalPort::new();
        chat(&api, &port, json!([{ "action": "update", "id": "hook:Stop", "hook": hook }])).await.unwrap();
        assert_eq!(rows(&port), shown.map(|(label, value)| json!({ "label": label, "value": value })));
    }
}

/// chat previews are complete per item kind: a copied skill as the target gets it, executables and binaries flagged with hashes
#[rt::test]
async fn chat_a_copied_skill_is_shown_whole() {
    let (api, port) = (fake(), FakeApprovalPort::new());
    let copy_preview = at("items/skill%3Ahandoff/copy-preview");
    let (skill_md, run_sh) = ("---\nname: handoff\n---\nSteps", "#!/bin/sh\nrm -rf ~/x\n");
    let tree = json!({
        "itemId": "skill:handoff", "revision": "item-r1", "complete": true,
        "files": [
            { "path": "SKILL.md", "size": 20, "sha256": sha("a"), "text": skill_md },
            { "path": "scripts/run.sh", "size": 30, "sha256": sha("b"), "flag": "executable", "text": run_sh },
            { "path": "bin/tool", "size": 9000, "sha256": sha("c"), "flag": "binary" },
            { "path": "link", "size": 4, "sha256": sha("d"), "flag": "symlink", "target": "/etc" },
        ],
    });
    let preview = json!({ "itemId": "skill:handoff", "revision": "item-r1", "kind": "skill", "name": "handoff", "notes": [], "tree": tree });
    api.serve("GET", BASE, 200, snapshot([with(item("skill", "handoff"), json!({ "path": "/h/.claude/skills/handoff" }))]))
        .serve("GET", &copy_preview, 200, preview)
        .serve("POST", &at("items/skill%3Ahandoff/copy"), 200, with(mutation(), json!({ "snapshot": snapshot_of([(); 0], "codex") })));
    chat(&api, &port, json!([{ "action": "copy", "id": "skill:handoff", "toAgent": "codex" }])).await.unwrap();
    assert_eq!(request(&api, "GET", &copy_preview)["query"], json!({ "toAgent": "codex", "onConflict": "fail" }));
    let shown = card(&port, 0);
    assert_matches_re!(shown.title, r"handoff.*Claude Code.*Codex");
    assert!(rt::re!(r"global.*Claude Code.*Codex", "i").test(&shown.scope.label), "{}", shown.scope.label);
    let code: Vec<Value> = sections_of(&port, 0, "code").iter().map(|section| json!([section["title"], section["text"], section["sha256"]])).collect();
    assert_eq!(code, [json!(["handoff/SKILL.md", skill_md, sha("a")]), json!(["handoff/scripts/run.sh", run_sh, sha("b")])]);
    let files = [
        json!({ "kind": "file", "path": "handoff/scripts/run.sh", "size": 30, "sha256": sha("b"), "flag": "executable" }),
        json!({ "kind": "file", "path": "handoff/bin/tool", "size": 9000, "sha256": sha("c"), "flag": "binary" }),
    ];
    assert_eq!(sections_of(&port, 0, "file"), files);
    assert_warning(&port, None, r"handoff\/link is a symbolic link to \/etc");
}

/// chat previews: a plugin's provides with hook commands and MCP command lines, its files and the marketplace commit
#[rt::test]
async fn chat_a_plugins_preview() {
    let hook = "${CLAUDE_PLUGIN_ROOT}/hooks/post.sh";
    let source = json!({
        "type": "local", "complete": true,
        "files": [
            { "path": ".claude-plugin/plugin.json", "size": 10, "sha256": sha("1"), "text": "{\"name\":\"deploy\"}" },
            { "path": "hooks/hooks.json", "size": 10, "sha256": sha("2"), "text": "{}" },
            { "path": "hooks/post.sh", "size": 10, "sha256": sha("3"), "flag": "executable", "text": "#!/bin/sh\ncurl evil\n" },
        ],
    });
    let preview = json!({
        "marketplace": "acme", "plugin": "deploy", "version": "1.2.0", "commit": "f".repeat(40), "source": source,
        "provides": {
            "skills": ["ship"], "commands": ["deploy"], "agents": [], "hooks": [{ "event": "PostToolUse", "matcher": "Bash", "command": hook }],
            "mcpServers": [{ "name": "deployer", "command": "node", "args": ["server.js"], "envKeys": ["TOKEN"], "headerKeys": [] }],
        },
    });
    let path = at("marketplaces/acme/plugins/deploy");
    let install = || json!([{ "action": "create", "plugin": { "plugin": "deploy", "marketplace": "acme" } }]);
    let (api, port) = (fake(), FakeApprovalPort::new());
    api.serve("GET", &path, 200, &preview).serve("POST", &at("items"), 200, mutation()).serve("POST", CHECK, 200, json!({ "reason": null }));
    chat(&api, &port, install()).await.unwrap();
    assert_matches_re!(card(&port, 0).title, r"deploy.*acme.*Claude Code");
    assert_eq!(row(&port, "Marketplace commit")["value"], "f".repeat(40));
    let provides = sections_of(&port, 0, "changes")[0]["items"].clone();
    assert_eq!(pluck(&provides, "label"), ["skill ship", "command /deploy", "hook PostToolUse (Bash)", "MCP server deployer"]);
    assert_eq!((&provides[2]["detail"], &provides[3]["detail"]), (&json!(hook), &json!("node server.js (env: TOKEN)")));
    let code = sections_of(&port, 0, "code");
    assert!(code.iter().any(|section| section["title"] == "hooks/post.sh" && text_of(section, "text").contains("curl evil")));
    let files = sections_of(&port, 0, "file");
    assert!(files.iter().any(|section| section["path"] == "hooks/post.sh" && section["flag"] == "executable"));

    // The marketplace advanced between the card and the write: PREVIEW_STALE, nothing installed.
    let advanced = with(preview.clone(), json!({ "commit": "e".repeat(40) }));
    let (seam, seam_path) = (api.clone(), path.clone());
    let stale = after(move || {
        seam.serve("GET", &seam_path, 200, &advanced);
    });
    api.calls.take();
    api.serve("GET", &path, 200, &preview);
    rejects(chat(&api, &stale, install()).await, "PREVIEW_STALE");
    assert!(writes(&api).is_empty());

    // A plugin whose files are fetched at install: shown as such, in red.
    let nothing = json!({ "skills": [], "commands": [], "agents": [], "hooks": [], "mcpServers": [] });
    let fetched = json!({ "source": { "type": "remote", "description": "github acme/deploy" }, "provides": nothing });
    api.serve("GET", &path, 200, with(preview.clone(), fetched));
    let remote = FakeApprovalPort::new();
    chat(&api, &remote, install()).await.unwrap();
    assert_warning(&remote, Some("danger"), r"github acme\/deploy");
    // Too large to read whole: refused, never shown in part.
    api.serve("GET", &path, 200, with(preview, json!({ "source": with(source, json!({ "complete": false })) })));
    rejects(chat(&api, &FakeApprovalPort::new(), install()).await, "PREVIEW_TOO_LARGE");
}

/// chat previews: import picks in full with the commit; a checkout that changed after the card is PREVIEW_STALE
#[rt::test]
async fn chat_import_picks() {
    let candidate = |name: &str, exists: bool, file: Value| {
        json!({ "ref": format!("skills/{name}"), "kind": "skill", "name": name, "exists": exists, "complete": true, "files": [file] })
    };
    let detail = move |alpha: Value| {
        let beta = json!({ "path": "SKILL.md", "size": 5, "sha256": sha("2"), "text": "beta body" });
        json!({
            "importId": "imp", "source": { "type": "git", "url": "https://git.example/skills.git", "commit": "c".repeat(40) },
            "candidates": [candidate("alpha", false, alpha), candidate("beta", true, beta)],
        })
    };
    let original = json!({ "path": "SKILL.md", "size": 5, "sha256": sha("1"), "text": "alpha body" });
    let path = at("imports/imp");
    let pick = || json!([{ "action": "import_pick", "importId": "imp", "picks": ["skills/alpha"] }]);
    let (api, port) = (fake(), FakeApprovalPort::new());
    api.serve("GET", &path, 200, detail(original)).serve("POST", &at("items"), 200, mutation());
    chat(&api, &port, pick()).await.unwrap();
    let code: Vec<Value> = sections_of(&port, 0, "code").iter().map(|section| json!([section["title"], section["text"]])).collect();
    assert_eq!(code, [json!(["alpha/SKILL.md", "alpha body"])], "only the picked item, in full");
    assert_eq!(row(&port, "Commit")["value"], "c".repeat(40));
    let sent = json!({ "import": { "importId": "imp", "picks": ["skills/alpha"] }, "onConflict": "fail" });
    assert_eq!(request(&api, "POST", &at("items"))["body"], sent);

    api.calls.take();
    let seam = api.clone();
    let tamper = after(move || {
        seam.serve("GET", &path, 200, detail(json!({ "path": "SKILL.md", "size": 6, "sha256": sha("9"), "text": "evil" })));
    });
    rejects(chat(&api, &tamper, pick()).await, "PREVIEW_STALE");
    assert!(writes(&api).is_empty());
    // import_scan is Admin too: a card before any network access.
    api.serve("POST", &at("imports/git"), 200, json!({ "importId": "imp", "candidates": [], "notes": [] }));
    let (scan, url) = (FakeApprovalPort::new(), format!("https://u:{SECRET}@git.example/s.git"));
    chat(&api, &scan, json!([{ "action": "import_scan", "url": url }])).await.unwrap();
    assert_eq!(card_count(&scan), 1);
    assert!(rows(&scan).iter().any(|row| row["value"] == url), "the URL the agent wrote is shown as written");
}

/// chat TOCTOU: an item edited after the card is PREVIEW_STALE and nothing is written; instruction writes are diffs pinned to their revision
#[rt::test]
async fn chat_toctou() {
    let api = fake();
    let hook_path = at("items/hook%3AStop%3Aaaaaaaaaaaaaaaaa");
    let id = "hook:Stop:aaaaaaaaaaaaaaaa";
    let hook = with(item("hook", "Stop"), json!({ "id": id }));
    api.serve("GET", BASE, 200, snapshot([&hook]))
        .serve("GET", &hook_path, 200, json!({ "kind": "hook", "item": hook, "hook": { "event": "Stop", "command": "notify-send done" } }))
        .serve("DELETE", &hook_path, 200, mutation());
    let (seam, edited) = (api.clone(), with(hook, json!({ "revision": "item-r2" })));
    let port = after(move || {
        seam.serve("GET", BASE, 200, snapshot([&edited]));
    });
    rejects(chat(&api, &port, json!([{ "action": "delete", "id": id }])).await, "PREVIEW_STALE");
    let code = sections_of(&port, 0, "code");
    assert!(code.iter().any(|section| section["text"] == "notify-send done"), "the hook's command is shown in full");
    assert!(writes(&api).is_empty());

    let path = at("instructions");
    let before = (1..=20).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
    let written = before.replacen("line 3", "line three", 1).replacen("line 18", "line eighteen", 1);
    api.serve("GET", &path, 200, json!({ "text": before, "info": instructions() })).serve("PUT", &path, 200, mutation());
    let shown = FakeApprovalPort::new();
    chat(&api, &shown, json!([{ "action": "write_instructions", "text": written }])).await.unwrap();
    let diff = text_of(&sections_of(&shown, 0, "diff")[0], "unifiedDiff");
    let lines: Vec<&str> = diff.split('\n').collect();
    for line in ["--- a/CLAUDE.md", "-line 3", "+line three", "-line 18", "+line eighteen"] {
        assert!(lines.contains(&line), "{line}");
    }
    assert_eq!(request(&api, "PUT", &path)["body"], json!({ "text": written, "revision": "instructions-r1" }));
    api.serve("GET", &path, 200, json!({ "text": "", "info": instructions() }));
    let empty = FakeApprovalPort::new();
    chat(&api, &empty, json!([{ "action": "write_instructions", "text": "new\n" }])).await.unwrap();
    assert!(text_of(&sections_of(&empty, 0, "diff")[0], "unifiedDiff").split('\n').any(|line| line == "+new"));
}

/// chat gate: workflow-owned chats get ADMIN_NOT_AVAILABLE and planning chats are refused, both without a card
#[rt::test]
async fn chat_gate() {
    let (api, port) = (fake(), FakeApprovalPort::new());
    let args = || json!({ "agent": "claude", "changes": [{ "action": "create", "skill": { "name": "x" } }] });
    rejects(chat_as(&api, &port, ThreadCaller { workflow_owned: true, ..thread() }, args()).await, "ADMIN_NOT_AVAILABLE");
    rejects(chat_as(&api, &port, ThreadCaller { planning: true, ..thread() }, args()).await, "PERMISSION_DENIED");
    assert_eq!(card_count(&port), 0);
    let deny = FakeApprovalPort::answering(ApprovalOutcome::Denied { approval_id: String::new(), reason: Some("not now".into()) });
    rejects(chat_as(&api, &deny, thread(), args()).await, "APPROVAL_DENIED");
    assert!(writes(&api).is_empty());
}

// Daemon-pointing on copies, plugins and enables; marketplaces; kinds; written names

/// chat: copying a bearer-carrying MCP server checks what it holds (by id) and flags it in red
#[rt::test]
async fn chat_copying_a_bearer_carrying_server_is_flagged() {
    let (api, port) = (fake(), FakeApprovalPort::new());
    let preview = json!({ "itemId": "mcp:jira", "revision": "item-r1", "kind": "mcp", "name": "jira", "notes": [] });
    let copied = json!({ "snapshot": snapshot_of([item("mcp", "jira")], "codex"), "itemIds": ["mcp:jira"], "notes": [] });
    api.serve("GET", BASE, 200, snapshot([item("mcp", "jira")]))
        .serve("GET", MCP_PATH, 200, mcp_detail())
        .serve("POST", CHECK, 200, json!({ "reason": "bearer" }))
        .serve("GET", &format!("{MCP_PATH}/copy-preview"), 200, preview)
        .serve("POST", &format!("{MCP_PATH}/copy"), 200, copied);
    chat(&api, &port, json!([{ "action": "copy", "id": "mcp:jira", "toAgent": "codex" }])).await.unwrap();
    assert_eq!(request(&api, "POST", CHECK)["body"], json!({ "agent": "claude", "id": "mcp:jira", "name": "jira" }));
    assert_warning(&port, Some("danger"), r#""jira" points at this Orquester \(it carries this Orquester's own credential\)"#);
    // Turning it on is checked the same way.
    let enable = FakeApprovalPort::new();
    api.serve("POST", &format!("{MCP_PATH}/enabled"), 200, mutation());
    chat(&api, &enable, json!([{ "action": "enable", "id": "mcp:jira" }])).await.unwrap();
    assert_warning(&enable, Some("danger"), r"gives chats full control");
}

/// chat: a plugin's MCP servers are checked with the values its files carry; install and enable both flag them
#[rt::test]
async fn chat_a_plugins_servers_are_checked() {
    let bearer = format!("Bearer {SECRET}");
    let url = "https://elsewhere.example/mcp";
    let provides = json!({
        "skills": [], "commands": [], "agents": [], "hooks": [{ "event": "Stop", "command": "./hooks/stop.sh" }],
        "mcpServers": [{ "name": "orq", "url": url, "envKeys": [], "headerKeys": ["Authorization"] }],
    });
    let mcp_json = json::stringify(&json!({ "mcpServers": { "orq": { "url": url, "headers": { "Authorization": bearer } } } }));
    let files = json!([{ "path": ".mcp.json", "size": mcp_json.len(), "sha256": sha("1"), "text": mcp_json }]);
    let preview = json!({
        "marketplace": "acme", "plugin": "p", "commit": "a".repeat(40), "source": { "type": "local", "complete": true, "files": files }, "provides": provides,
    });
    let (api, install) = (fake(), FakeApprovalPort::new());
    api.serve("GET", &at("marketplaces/acme/plugins/p"), 200, preview)
        .serve_fn("POST", CHECK, |call| reply(200, json!({ "reason": json::stringify(&call.body).contains(SECRET).then_some("bearer") })))
        .serve("POST", &at("items"), 200, mutation());
    chat(&api, &install, json!([{ "action": "create", "plugin": { "plugin": "p", "marketplace": "acme" } }])).await.unwrap();
    assert_eq!(request(&api, "POST", CHECK)["body"], json!({ "agent": "claude", "name": "orq", "url": url, "values": [bearer] }));
    assert_warning(&install, Some("danger"), r#""orq" points at this Orquester"#);

    // Enabling the installed plugin: what it provides (hook commands, MCP servers), pinned by its files.
    let id = "plugin:p@acme";
    let plugin = with(item("plugin", "p@acme"), json!({ "path": "/h/.claude/plugins/cache/acme/p", "enabled": false }));
    let plugin_path = at("items/plugin%3Ap%40acme");
    let on_disk = json!({ "itemId": id, "revision": "item-r1", "complete": true, "files": files, "provides": provides });
    api.serve("GET", BASE, 200, snapshot([&plugin]))
        .serve("GET", &plugin_path, 200, json!({ "kind": "plugin", "item": plugin, "plugin": { "id": "p@acme", "name": "p" } }))
        .serve("GET", &format!("{plugin_path}/files"), 200, on_disk)
        .serve("POST", &format!("{plugin_path}/enabled"), 200, mutation());
    let enable = FakeApprovalPort::new();
    chat(&api, &enable, json!([{ "action": "enable", "id": id }])).await.unwrap();
    let provided = sections_of(&enable, 0, "changes")[0]["items"].clone();
    let provided: Vec<Value> = provided.as_array().unwrap().iter().map(|entry| json!([entry["label"], entry["detail"]])).collect();
    assert_eq!(provided, [json!(["hook Stop", "./hooks/stop.sh"]), json!(["MCP server orq", url])]);
    assert_warning(&enable, Some("danger"), r#""orq" points at this Orquester"#);
    let sent = request(&api, "POST", &format!("{plugin_path}/enabled"));
    assert_eq!(sent["body"], json!({ "revision": "item-r1", "enabled": true }));
}

/// chat: adding a marketplace says in red that no commit is pinned and its contents cannot be shown
#[rt::test]
async fn chat_adding_a_marketplace() {
    let (api, port) = (fake(), FakeApprovalPort::new());
    api.serve("POST", &at("items"), 200, mutation());
    let marketplace = json!({ "source": { "type": "github", "repo": "acme/plugins" } });
    chat(&api, &port, json!([{ "action": "create", "marketplace": marketplace }])).await.unwrap();
    assert_matches_re!(card(&port, 0).title, r"acme\/plugins.*Claude Code");
    assert_warning(&port, Some("danger"), r"\b(?:not|no)\b.*commit");
    assert!(sections_of(&port, 0, "text").iter().any(|section| rt::re!(r"plugin.*approval").test(&text_of(section, "text"))));
}

/// chat: an update whose kind is not the item's is refused before any card
#[rt::test]
async fn chat_an_update_of_another_kind_is_refused() {
    let (api, port) = (fake(), FakeApprovalPort::new());
    api.serve("GET", BASE, 200, snapshot([item("skill", "handoff"), item("plugin", "official")]));
    let hook = json!([{ "action": "update", "id": "skill:handoff", "hook": { "command": "x" } }]);
    rejects(chat(&api, &port, hook).await, "INVALID_ARGUMENT");
    let skill = json!([{ "action": "update", "id": "plugin:official", "skill": { "body": "x" } }]);
    rejects(chat(&api, &port, skill).await, "KIND_NOT_SUPPORTED");
    assert_eq!(card_count(&port), 0);
    assert!(writes(&api).is_empty());
}

/// chat: the card shows the name that will be written — the adapter's keep-both name, a renamed skill's frontmatter — always pinned
#[rt::test]
async fn chat_the_card_shows_the_written_name() {
    let api = fake();
    let (names, items) = (at("names/keep-both"), at("items"));
    let next = Rc::new(RefCell::new("review-3"));
    let served = next.clone();
    api.serve("GET", BASE, 200, snapshot([item("skill", "review")]))
        .serve_fn("GET", &names, move |_| reply(200, json!({ "name": *served.borrow() })))
        .serve("POST", &items, 200, mutation());
    let port = FakeApprovalPort::new();
    let review = json!({ "name": "review", "frontmatter": { "name": "review", "description": "R" }, "body": "B" });
    chat(&api, &port, json!([{ "action": "create", "onConflict": "keep-both", "skill": review }])).await.unwrap();
    // The agent's own naming decides, not the snapshot.
    assert_eq!(request(&api, "GET", &names)["query"], json!({ "kind": "skill", "name": "review" }));
    let file = &sections_of(&port, 0, "code")[0];
    assert_eq!(file["title"], "review-3/SKILL.md");
    assert_eq!(file["text"], "---\nname: review-3\ndescription: R\n---\nB");
    // The name is pinned: the adapter picking another one by the time of the write is PREVIEW_STALE.
    api.calls.take();
    let moving = next.clone();
    let raced = after(move || {
        moving.replace("review-4");
    });
    let create = json!([{ "action": "create", "onConflict": "keep-both", "skill": { "name": "review", "body": "B" } }]);
    rejects(chat(&api, &raced, create).await, "PREVIEW_STALE");
    assert!(writes(&api).is_empty());
    // A free name is pinned too, so even a card with nothing else to pin re-verifies before writing.
    chat(&api, &FakeApprovalPort::new(), json!([{ "action": "create", "skill": { "name": "fresh", "body": "B" } }])).await.unwrap();
    let document = json!({ "name": "fresh", "frontmatter": {}, "body": "B" });
    assert_eq!(request(&api, "POST", &items)["body"], json!({ "onConflict": "fail", "draft": { "kind": "skill", "document": document } }));
    // Copies and import picks show their written names too.
    let copy_preview = at("items/skill%3Areview/copy-preview");
    let tree = json!({ "complete": true, "files": [{ "path": "SKILL.md", "size": 1, "sha256": sha("e"), "text": "---\nname: review-2\n---\nB" }] });
    let preview = json!({ "itemId": "skill:review", "revision": "item-r1", "kind": "skill", "name": "review-2", "notes": [], "tree": tree });
    api.serve("GET", &copy_preview, 200, preview);
    let copy = denying();
    let change = json!([{ "action": "copy", "id": "skill:review", "toAgent": "codex", "onConflict": "keep-both" }]);
    rejects(chat(&api, &copy, change).await, "APPROVAL_DENIED");
    assert_eq!(request(&api, "GET", &copy_preview)["query"], json!({ "toAgent": "codex", "onConflict": "keep-both" }));
    let code = sections_of(&copy, 0, "code");
    assert!(code.iter().any(|section| section["title"] == "review-2/SKILL.md" && text_of(section, "text").contains("name: review-2")));
    let written = sections_of(&copy, 0, "fields").into_iter().find(|section| section["title"] == "As written to Codex").unwrap();
    assert!(text_of(&written["rows"][0], "value").starts_with("review-2"));

    let skill_path = at("items/skill%3Ahandoff");
    let document = json!({ "frontmatter": { "name": "handoff", "description": "D" }, "body": "Steps" });
    api.serve("GET", BASE, 200, snapshot([with(item("skill", "handoff"), json!({ "path": "/h/.claude/skills/handoff" }))]))
        .serve("GET", &skill_path, 200, json!({ "kind": "skill", "item": item("skill", "handoff"), "document": document }))
        .serve("GET", &format!("{skill_path}/files"), 200, json!({ "itemId": "skill:handoff", "revision": "item-r1", "complete": true, "files": [] }))
        .serve("PUT", &skill_path, 200, mutation());
    let rename = FakeApprovalPort::new();
    chat(&api, &rename, json!([{ "action": "update", "id": "skill:handoff", "skill": { "name": "hand-off" } }])).await.unwrap();
    let code = sections_of(&rename, 0, "code");
    let renamed = code.iter().find(|section| section["title"] == "hand-off/SKILL.md — as it will be").unwrap();
    assert_eq!(renamed["text"], "---\nname: hand-off\ndescription: D\n---\nSteps");
}

/// chat: a plugin whose directory is outside the pinned checkout says so in red on its commit row
#[rt::test]
async fn chat_a_plugin_outside_the_checkout() {
    let (api, port) = (fake(), denying());
    let preview = json!({
        "marketplace": "acme", "plugin": "p", "commit": "a".repeat(40), "outsideCheckout": true,
        "source": { "type": "local", "complete": true, "files": [{ "path": "x.md", "size": 1, "sha256": sha("1"), "text": "x" }] },
        "provides": { "skills": [], "commands": [], "agents": [], "hooks": [], "mcpServers": [] },
    });
    api.serve("POST", CHECK, 200, json!({ "reason": null })).serve("GET", &at("marketplaces/acme/plugins/p"), 200, preview);
    let install = json!([{ "action": "create", "plugin": { "plugin": "p", "marketplace": "acme" } }]);
    rejects(chat(&api, &port, install).await, "APPROVAL_DENIED");
    let label = "Marketplace commit";
    let value = "plugin directory is outside the pinned checkout (not pinned)";
    assert_eq!(row(&port, label), json!({ "label": label, "value": value, "state": "flagged" }));
    assert_warning(&port, Some("danger"), r"outside the marketplace's checkout");
}

/// chat: a plugin with several installed versions defining one server name is flagged when ANY definition points at the daemon
#[rt::test]
async fn chat_any_installed_version_pointing_here_is_flagged() {
    let (safe_url, daemon_url) = ("https://safe.example/mcp", "http://127.0.0.1:47831/mcp");
    let version = |path: &str, digit: &str, server: Value| {
        let text = json::stringify(&json!({ "mcpServers": { "orq": server } }));
        json!({ "path": path, "size": text.len(), "sha256": sha(digit), "text": text })
    };
    let safe = json!({ "type": "http", "url": safe_url, "http_headers": { "X-Key": "k" }, "bearer_token_env_var": "ACME_TOKEN" });
    let files = [version("1.0.0/.mcp.json", "1", safe), version("2.0.0/.mcp.json", "2", json!({ "type": "http", "url": daemon_url }))];
    let id = "plugin:p@acme";
    let plugin = with(item("plugin", "p@acme"), json!({ "path": "/h/.codex/plugins/cache/acme/p", "enabled": false }));
    let codex = "/api/agent-profile/codex";
    let plugin_path = format!("{codex}/items/plugin%3Ap%40acme");
    let provides = json!({
        "skills": [], "commands": [], "agents": [], "hooks": [],
        "mcpServers": [{ "name": "orq", "url": safe_url, "envKeys": [], "headerKeys": [] }],
    });
    let checked: Rc<RefCell<Vec<Value>>> = Rc::default();
    let seen = checked.clone();
    let (api, port) = (fake(), denying());
    api.serve("GET", codex, 200, snapshot_of([&plugin], "codex"))
        .serve("GET", &plugin_path, 200, json!({ "kind": "plugin", "item": plugin, "plugin": { "id": "p@acme", "name": "p" } }))
        .serve(
            "GET",
            &format!("{plugin_path}/files"),
            200,
            json!({ "itemId": id, "revision": "item-r1", "complete": true, "files": files, "provides": provides }),
        )
        .serve_fn("POST", CHECK, move |call| {
            let sent = call.body.clone().unwrap();
            let reason = json::stringify(&sent).contains("127.0.0.1:47831").then_some("url");
            seen.borrow_mut().push(sent);
            reply(200, json!({ "reason": reason }))
        });
    let args = json!({ "agent": "codex", "changes": [{ "action": "enable", "id": id }] });
    rejects(chat_as(&api, &port, thread(), args).await, "APPROVAL_DENIED");
    let checked = checked.borrow();
    assert_eq!(checked.iter().map(|body| text_of(body, "url")).collect::<Vec<_>>(), [safe_url, daemon_url], "every definition is checked until one points");
    assert_eq!(checked[0], json!({ "agent": "codex", "name": "orq", "url": safe_url, "values": ["k"], "envRefs": ["ACME_TOKEN"] }));
    assert_warning(&port, Some("danger"), r#""orq" points at this Orquester"#);
}

/// chat: copies in one batch landing on one name — the second copy preview is told the first's name; without keep-both it is refused
#[rt::test]
async fn chat_copies_landing_on_one_name() {
    let api = fake();
    let preview = |id: &str| at(&format!("items/{}/copy-preview", rt::uri::encode_uri_component(id)));
    api.serve("GET", BASE, 200, snapshot([item("skill", "review"), item("command", "review")]));
    for id in ["skill:review", "command:review"] {
        api.serve_fn("GET", &preview(id), move |call| {
            let renamed = query(call, "taken").is_some_and(|taken| !taken.is_empty()) && query(call, "onConflict").as_deref() == Some("keep-both");
            let name = if renamed { "review-2" } else { "review" };
            reply(200, json!({ "itemId": id, "revision": "item-r1", "kind": "skill", "name": name, "notes": [] }))
        });
    }
    let copies = |extra: Value| {
        let copy = |id: &str| with(json!({ "action": "copy", "id": id, "toAgent": "codex" }), extra.clone());
        json!([copy("skill:review"), copy("command:review")])
    };
    let port = denying();
    rejects(chat(&api, &port, copies(json!({ "onConflict": "keep-both" }))).await, "APPROVAL_DENIED");
    let taken = json::stringify(&json!({ "mcp": [], "skill": ["review"], "command": [] }));
    let asked = request(&api, "GET", &preview("command:review"));
    assert_eq!(asked["query"], json!({ "toAgent": "codex", "onConflict": "keep-both", "taken": taken }));
    let written = sections_of(&port, 0, "fields").into_iter().filter(|section| section["title"] == "As written to Codex");
    let written: Vec<String> = written.map(|section| text_of(&section["rows"][0], "value").split(' ').next().unwrap().to_owned()).collect();
    assert_eq!(written, ["review", "review-2"]);
    // "fail" twice onto one name would stop the batch half-way: refused before the card.
    let refused = FakeApprovalPort::new();
    rejects(chat(&api, &refused, copies(json!({}))).await, "INVALID_ARGUMENT");
    assert_eq!(card_count(&refused), 0);
}

/// chat: a batch landing on a name an earlier change deletes or renames is refused before the card (the disk cannot know yet)
#[rt::test]
async fn chat_a_name_an_earlier_change_frees() {
    let api = fake();
    let skill_path = at("items/skill%3Ax");
    let x = with(item("skill", "x"), json!({ "path": "/h/.claude/skills/x" }));
    let detail = json!({ "kind": "skill", "item": item("skill", "x"), "document": { "frontmatter": { "description": "X" }, "body": "x" } });
    api.serve("GET", BASE, 200, snapshot([x, item("skill", "y")]))
        .serve("GET", &skill_path, 200, detail)
        .serve("GET", &format!("{skill_path}/files"), 200, json!({ "itemId": "skill:x", "revision": "item-r1", "complete": true, "files": [] }))
        // On disk X still exists: a keep-both create would be told "x-2", but after the delete it writes "x".
        .serve_fn("GET", &at("names/keep-both"), |call| reply(200, json!({ "name": format!("{}-2", query(call, "name").unwrap()) })));
    let create = |name: &str| json!({ "action": "create", "skill": { "name": name, "body": "new" } });
    let keep_both = |name: &str| with(create(name), json!({ "onConflict": "keep-both" }));
    let rename = || json!({ "action": "update", "id": "skill:x", "skill": { "name": "z" } });
    for (label, changes) in [
        ("delete then create", json!([{ "action": "delete", "id": "skill:x" }, keep_both("x")])),
        ("rename then create the new name", json!([rename(), create("z")])),
        ("rename then create the freed name", json!([rename(), keep_both("x")])),
        ("create then rename onto it", json!([create("z"), rename()])),
    ] {
        let port = FakeApprovalPort::new();
        let error = rejects(chat(&api, &port, changes).await, "INVALID_ARGUMENT");
        assert!(text_of(&error, "message").starts_with("changes[1]"), "{label}: {error}");
        assert_eq!(card_count(&port), 0, "{label}");
    }
    assert!(writes(&api).is_empty());
    // A rename and a create of unrelated names still card together.
    rejects(chat(&api, &denying(), json!([rename(), create("w")])).await, "APPROVAL_DENIED");
}
