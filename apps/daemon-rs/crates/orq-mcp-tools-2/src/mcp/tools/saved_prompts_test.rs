use super::super::direct_testing::{Rig, reply, section, tool};
use super::{saved_prompts_family, unified_diff};
use orq_api_5::api_pkg::{AdminFamily, AgentRuntimeMode};
use orq_contracts_1::mcp::daemon_api_contract::DaemonMethod;
use orq_mcp_1::mcp::result::{MAX_RESULT_BYTES, result_bytes};
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, Tier, ToolCaller};
use rt::json;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

fn prompt(id: &str, over: Value) -> Value {
    let mut prompt = json!({
        "id": id, "title": id, "description": "", "body": "one\ntwo", "tags": [], "projectPath": null, "pinned": false, "createdAt": "1", "updatedAt": "1", "lastUsedAt": null,
        "useCount": 0
    });
    prompt.as_object_mut().unwrap().extend(over.as_object().unwrap().clone());
    prompt
}

/// A library behind the routes, and the workflows its reference index names.
struct Library {
    rig: Rig,
    prompts: Rc<RefCell<Vec<Value>>>,
    uses: Rc<RefCell<Value>>,
}

fn library(prompts: impl FnOnce(&str) -> Vec<Value>) -> Library {
    let rig = Rig::new(&["acme/api", "acme/web", "beta/app"]);
    let prompts = Rc::new(RefCell::new(prompts(&rig.root)));
    let uses = Rc::new(RefCell::new(json!({ "workflows": [] })));
    let (listed, written, used) = (prompts.clone(), prompts.clone(), uses.clone());
    rig.api
        .on_fn(DaemonMethod::Get, "/api/saved-prompts", move |_| Ok(reply(200, json!({ "prompts": *listed.borrow() }))))
        .on_fn(DaemonMethod::Get, "/api/workflow-references/prompts/*", move |_| Ok(reply(200, used.borrow().clone())))
        .on(DaemonMethod::Delete, "/api/saved-prompts/*", reply(204, Value::Null))
        .on_fn(DaemonMethod::Put, "/api/saved-prompts/*", move |call| {
            let id = call.path.rsplit('/').next().unwrap();
            let mut prompt = written.borrow().iter().find(|prompt| prompt["id"] == id).unwrap().clone();
            let mut patch = call.body.clone().unwrap().as_object().unwrap().clone();
            patch.shift_remove("expectWorkflowUses");
            prompt.as_object_mut().unwrap().extend(patch);
            Ok(reply(200, prompt))
        });
    Library { rig, prompts, uses }
}

fn below_full(chat: ThreadCaller) -> ToolCaller {
    ThreadCaller { runtime_mode: AgentRuntimeMode::Auto, ..chat }.into()
}

#[rt::test]
async fn the_list_orders_filters_and_hides_other_workspaces_from_a_limited_chat() {
    let Library { rig, .. } = library(|root| {
        let by = json!({ "kind": "agent", "threadId": "t9", "agent": "codex", "title": "Beta chat" });
        let uses = json!([{ "workflowId": "wf_1", "name": "Own", "workspace": "acme" }, { "workflowId": "wf_2", "name": "Beta secret", "workspace": "beta" }]);
        vec![
            prompt("b-global", json!({ "createdBy": by, "usedByWorkflows": uses })),
            prompt("a-pinned", json!({ "pinned": true, "tags": ["Docs"] })),
            prompt("own", json!({ "projectPath": format!("{root}/acme/api") })),
            prompt("sibling", json!({ "projectPath": format!("{root}/acme/web"), "createdBy": by })),
            prompt("beta", json!({ "projectPath": format!("{root}/beta/app"), "createdBy": by })),
        ]
    });
    let list = tool(saved_prompts_family(), "list_saved_prompts");
    let ids = |result: &Value| result["prompts"].as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let limited = rig.call(&list, json!({}), below_full(rig.chat("acme/api"))).await.unwrap().result;
    assert_eq!((ids(&limited), &limited["sharedElsewhere"]), (["own", "sibling", "a-pinned", "b-global"].map(str::to_owned).to_vec(), &json!(1)));
    let global = limited["prompts"][3].clone();
    assert_eq!(global["createdBy"], json!({ "kind": "agent" }), "no tab names its chat");
    assert_eq!((&global["usedByWorkflows"][0]["name"], &global["usedByWorkflowsElsewhere"]), (&json!("Own"), &json!(1)));
    assert_eq!((&global["bodyChars"], global.get("body"), &global["scope"]), (&json!(7), None, &json!("global")));
    let full = rig.call(&list, json!({}), rig.chat("acme/api").into()).await.unwrap().result;
    assert_eq!((ids(&full).len(), full.get("sharedElsewhere"), &full["prompts"][0]["createdBy"]["title"]), (5, None, &json!("Beta chat")));
    let found = rig.call(&list, json!({ "query": " DOCS ", "includeBody": true }), ToolCaller::External).await.unwrap().result;
    assert_eq!((ids(&found), &found["prompts"][0]["body"]), (vec!["a-pinned".to_owned()], &json!("one\ntwo")));
}

#[rt::test]
async fn a_list_over_the_cap_keeps_what_fits() {
    let Library { rig, prompts, .. } = library(|_| (0..5).map(|n| prompt(&format!("p{n}"), json!({ "body": "x".repeat(20_000) }))).collect());
    let list = tool(saved_prompts_family(), "list_saved_prompts");
    let cut = rig.call(&list, json!({ "includeBody": true }), ToolCaller::External).await.unwrap().result;
    assert_eq!((cut["prompts"].as_array().unwrap().len(), &cut["truncated"], &cut["omittedPrompts"]), (2, &json!(true), &json!(3)));
    *prompts.borrow_mut() = vec![prompt("big", json!({ "body": "é".repeat(60_000) }))];
    let head = rig.call(&list, json!({ "includeBody": true }), ToolCaller::External).await.unwrap().result;
    assert_eq!((&head["prompts"][0]["bodyTruncated"], head.get("omittedPrompts")), (&json!(true), None));
    assert!((MAX_RESULT_BYTES - 40..=MAX_RESULT_BYTES).contains(&result_bytes(&head)), "{}", result_bytes(&head));
}

#[rt::test]
async fn the_stored_prompt_decides_the_tier_and_the_card() {
    let Library { rig, uses, .. } = library(|_| vec![prompt("mine", json!({})), prompt("made", json!({ "createdBy": { "kind": "agent", "threadId": "me" } }))]);
    let update = tool(saved_prompts_family(), "update_saved_prompts");
    let made = rig.call(&update, json!({ "action": "update", "id": "made", "body": "new" }), rig.chat("acme/api").into()).await.unwrap();
    assert_eq!((made.tier, made.card.is_none(), &made.result["prompt"]["body"]), (Tier::Act, true, &json!("new")));
    let sent = rig.api.calls.borrow().iter().find(|call| call.method == DaemonMethod::Put).unwrap().body.clone();
    assert_eq!(sent, Some(json!({ "body": "new", "expectWorkflowUses": [] })));

    let mine = rig.call(&update, json!({ "action": "update", "id": "mine", "title": " Mine ", "body": "one\n2", "tags": ["a", "b"] }), rig.chat("acme/api").into()).await.unwrap();
    let card = mine.card.unwrap();
    assert_eq!((mine.tier, card.family, card.scope_label.as_str()), (Tier::Admin, Some(AdminFamily::SavedPrompts), "Global — every project"));
    assert_eq!(section(&card.sections, "Title")["unifiedDiff"], "--- a/title\n+++ b/title\n@@ -1,1 +1,1 @@\n-mine\n+Mine");
    assert_eq!(section(&card.sections, "Body")["unifiedDiff"], "--- a/body\n+++ b/body\n@@ -1,2 +1,2 @@\n one\n-two\n+2");
    assert_eq!(section(&card.sections, "Other changes")["rows"], json!([{ "label": "Tags (before)", "value": "—" }, { "label": "Tags (after)", "value": "a, b" }]));

    *uses.borrow_mut() = json!({ "workflows": [{ "workflowId": "wf_1", "name": "Nightly", "nodes": [] }] });
    let used = rig.call(&update, json!({ "action": "delete", "id": "made" }), rig.chat("acme/api").into()).await.unwrap();
    let card = used.card.unwrap();
    assert_eq!((card.family, card.workflow_referenced_prompt), (Some(AdminFamily::Workflows), Some(true)));
    assert!(json::stringify(&card.sections).contains("A workflow runs this prompt: deleting it breaks their agent blocks."));
    assert_eq!(rig.api.calls.borrow().last().unwrap().query.as_ref().unwrap()["expectWorkflowUses"], "wf_1");
    *uses.borrow_mut() = json!({ "workflows": [], "unknownReason": "unreadable" });
    let unknown = rig.call(&update, json!({ "action": "delete", "id": "made" }), rig.chat("acme/api").into()).await.unwrap();
    assert_eq!(unknown.card.unwrap().family, Some(AdminFamily::Workflows), "unknown uses count as used");
    assert_eq!(rig.api.calls.borrow().last().unwrap().query, None);
}

#[rt::test]
async fn a_prompt_that_changed_after_the_check_is_not_written() {
    let Library { rig, prompts, uses } = library(|_| vec![prompt("mine", json!({})), prompt("made", json!({ "createdBy": { "kind": "agent" } }))]);
    let update = tool(saved_prompts_family(), "update_saved_prompts");
    let edit = |id: &str| json!({ "action": "update", "id": id, "body": "new" });
    let stale = rig.call_after(&update, edit("mine"), rig.chat("acme/api").into(), || prompts.borrow_mut()[0]["updatedAt"] = "2".into()).await.unwrap_err();
    assert_eq!((stale.code(), stale.message()), (Some("PREVIEW_STALE"), "The saved prompt \"mine\" changed after the card opened; nothing was done."));
    let gained = || *uses.borrow_mut() = json!({ "workflows": [{ "workflowId": "wf_1" }] });
    let used = rig.call_after(&update, edit("made"), rig.chat("acme/api").into(), gained).await.unwrap_err();
    assert_eq!(used.code(), Some("PERMISSION_DENIED"));
    let moved = format!("{}/beta/app", rig.root);
    let moved = rig.call_after(&update, edit("mine"), rig.chat("acme/api").into(), || prompts.borrow_mut()[0]["projectPath"] = moved.into()).await.unwrap_err();
    assert!(moved.message().starts_with("The project the saved prompt \"mine\" belongs to changed after the check"), "{}", moved.message());
    assert!(rig.api.calls.borrow().iter().all(|call| call.method == DaemonMethod::Get));
}

#[test]
fn a_diff_keeps_far_changes_in_their_own_hunks() {
    let before: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
    let mut after = before.clone();
    after[1] = "line two".into();
    after.remove(17);
    after.insert(4, "new".into());
    let diff = unified_diff(&before.join("\n"), &after.join("\n"), "body");
    assert_eq!(
        diff,
        "--- a/body\n+++ b/body\n@@ -1,7 +1,8 @@\n line 1\n-line 2\n+line two\n line 3\n line 4\n+new\n line 5\n line 6\n line 7\n@@ -15,6 +16,5 @@\n line 15\n line 16\n line 17\n-line 18\n line 19\n line 20"
    );
}
