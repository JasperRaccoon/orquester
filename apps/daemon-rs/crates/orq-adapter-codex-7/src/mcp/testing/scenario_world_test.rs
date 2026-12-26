//! The world run for real, both transports into it.
use super::{ChatSeed, ScenarioWorld, SettleOptions, WorkspaceSeed, out, scenario_world};
use fastify::Inject;
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeMode, ToolApprovalAnswer, ToolApprovalDecision};
use serde_json::{Value, json};
use std::rc::Rc;

async fn world() -> Rc<ScenarioWorld> {
    let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    scenario_world(WorkspaceSeed {
        projects: IndexMap::from([("jaspersito".to_owned(), names(&["orquester", "orquester-3"])), ("acme".to_owned(), names(&["site", "docs"]))]),
        git_accounts: IndexMap::from([("jaspersito".to_owned(), "acct-jasper".to_owned()), ("acme".to_owned(), "acct-acme".to_owned())]),
    })
    .await
    .unwrap()
}
fn answer(decision: ToolApprovalDecision, reason: Option<&str>) -> ToolApprovalAnswer {
    ToolApprovalAnswer { decision, grant: None, remember: false, reason: reason.map(str::to_owned), secrets: None }
}

#[rt::test]
async fn a_chat_opens_a_session_in_another_project_with_and_without_a_card() {
    let w = world().await;
    let (orq, orq3) = (w.project("jaspersito/orquester"), w.project("jaspersito/orquester-3"));
    let ask = || json!({ "project": "jaspersito/orquester-3", "agent": "codex", "prompt": "Survey the repo.", "reply": "none" });
    w.host.add_chat("full", ChatSeed { project: orq.clone(), ..Default::default() });
    w.host.user_turn("full", "Open a Codex chat in orquester-3.");
    let opened = out(&w.uncarded("full", "create_session", ask()).await.unwrap());
    let id = opened["sessionId"].as_str().unwrap_or_else(|| panic!("{opened}"));
    let tab = w.host.tab(id).unwrap();
    assert_eq!((tab.project_path.as_str(), tab.ref_id.as_str()), (orq3.as_str(), "codex"));
    assert_eq!(tab.lineage.unwrap().parent_thread_id, "full");
    assert_eq!(w.host.posts_to(id).len(), 1);

    w.host.add_chat("auto", ChatSeed { project: orq, runtime_mode: Some(RuntimeMode::Auto), ..Default::default() });
    w.host.user_turn("auto", "Open a chat in orquester-3.");
    let tabs = w.host.tabs.borrow().len();
    let denied = w.carded("auto", "create_session", ask(), answer(ToolApprovalDecision::Deny, Some("Not in that project"))).await.unwrap();
    assert!(denied.card.title.contains("jaspersito/orquester-3"), "{}", denied.card.title);
    assert_eq!(out(&denied.result)["code"], "APPROVAL_DENIED");
    assert_eq!(w.host.tabs.borrow().len(), tabs);
    let approved = w.carded("auto", "create_session", ask(), answer(ToolApprovalDecision::Approve, None)).await.unwrap();
    assert_eq!(out(&approved.result)["toolApproval"]["outcome"], "approved");

    // A card nobody expects fails the call, denied; one nobody opens fails the wait, and its waiter gets no later card.
    assert_eq!(w.uncarded("auto", "create_session", ask()).await.unwrap_err().message(), "the call opened a card");
    assert_eq!(w.host.tabs.borrow().len(), tabs + 1);
    let none = w.carded("full", "create_session", ask(), answer(ToolApprovalDecision::Deny, None)).await.unwrap_err();
    assert!(none.message().starts_with("create_session opened no card; it answered {"), "{none}");
    w.carded("auto", "create_session", ask(), answer(ToolApprovalDecision::Deny, None)).await.unwrap();
    w.close().await.unwrap();
    w.close().await.unwrap();
    assert!(!rt::fs::sync::exists(&w.root));
}

#[rt::test]
async fn an_external_client_and_the_gui_read_the_same_world_and_a_reply_comes_back() {
    let w = world().await;
    let site = w.project("acme/site");
    w.host.add_chat("asker", ChatSeed { project: site.clone(), ..Default::default() });
    let listed = out(&w.external("list_sessions", json!({})).await.unwrap());
    assert!(rt::json::stringify(&listed).contains("asker"), "{listed}");
    let workspaces = w.user("/api/workspaces").await.unwrap();
    assert_eq!((workspaces.status, &workspaces.body[1]["gitAccount"]["login"]), (200, &json!("acme-bot")));
    let projects = w.user("/api/workspaces/jaspersito/projects").await.unwrap().body;
    assert_eq!(projects[1]["repoId"], "github.com/jaspersito/orquester");
    let missing = w.user("/api/workspaces/nope/projects").await.unwrap();
    assert_eq!((missing.status, missing.body), (404, Value::Null));
    let accounts = w.user("/api/agent-accounts").await.unwrap().body;
    assert_eq!(accounts, json!({ "accounts": [], "defaults": { "claude": null, "codex": null, "grok": null } }));
    let usage = w.user("/api/usage/chat-threads?agent=claude").await.unwrap();
    assert_eq!((usage.status, &usage.body["code"]), (400, &json!("INVALID_REQUEST")));
    let refused = w.user(Inject::post("/api/sessions").json(&json!({ "kind": "agent-chat", "projectPath": site, "profileId": "nope" }))).await.unwrap();
    assert_eq!((refused.status, &refused.body["code"]), (400, &json!("PROFILE_NOT_FOUND")));

    // A question to a new chat: its settled turn's reply is delivered to the asker by the router and the queue.
    w.host.user_turn("asker", "Ask the docs.");
    let asked = json!({ "prompt": "What is it?", "reply": "notify" });
    let opened = out(&w.uncarded("asker", "create_session", asked).await.unwrap());
    let child = opened["sessionId"].as_str().unwrap_or_else(|| panic!("{opened}"));
    w.host.settle("asker", "Waiting.", SettleOptions::default());
    let posted = w.host.next_post("asker");
    w.host.settle(child, "The answer is 42.", SettleOptions::default());
    w.drain().await.unwrap();
    posted.await;
    assert!(rt::json::stringify(&w.host.posts_to("asker")).contains("The answer is 42."));
    w.close().await.unwrap();
}
