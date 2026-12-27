//! Port of apps/daemon/src/mcp/scenarios.test.ts
//!
//! Scenario tests over the integrated unified MCP (design 2026-10-15 §14.2.11; plan Task 15): every call goes through a REAL transport (the
//! socket-only session-tool route as the agent host makes it (chat audience), or the remote `/mcp` (external audience)) into THE executor, the gate,
//! the real approval port and card routes, and the daemon's real routes and stores, over a fake agent host (`mcp::testing::scenario_world`). A
//! person answers each card on its card route as the GUI does, and each scenario asserts what was persisted.
//!
//! Expected outcomes come from the spec: §5.2 (the gate matrix, S13), §5.3 (turn policy), §5.4 (workflow-owned), §6 (tiers), §7 (cards, grants),
//! §8 (conversation), §9.4 (every chat tool in every chat), §12.1 (daemon-pointing servers), and the ledger's rulings.
use crate::assert_match;
use crate::support::*;
use indexmap::IndexSet;
use mcp_sdk::types::CallToolResult;
use orq_adapter_claude_2::agent_host::adapters::claude::session_tools::{claude_denied_mcp_servers, claude_disallowed_tools};
use orq_adapter_codex_4::agent_host::adapters::codex::session_tools::codex_deny_config;
use orq_adapter_codex_7::mcp::testing::scenario_world::{
    ChatSeed, DAEMON_BEARER, DAEMON_PORT, HOST_BEARER, ScenarioWorld, SettleOptions, UserResponse, WorkspaceSeed, out, scenario_world, write_home_file,
};
use orq_adapter_grok_2::agent_host::adapters::grok::session_tools::{GROK_UNREACHABLE_SHADOW_URL, GrokSessionToolsLaunch, grok_session_mcp_servers};
use orq_adapter_opencode_1::agent_host::adapters::opencode::session_tools::{SessionToolIsolation, with_session_tool_rules};
use orq_agent_host_support_1::agent_host::host_protocol::daemon_routes_for_host;
use orq_api_5::api_pkg::{AgentProfileAgentId, ToolTier, session_profile_routes};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ToolApprovalAnswer, agent_chat_routes, parse_thread_message};
use orq_api_workflows_2::api_pkg::workflows::types::workflow_routes;
use orq_config_3::config_pkg::{agent_chat_threads_dir, agent_tool_approvals_journal_file, agent_tools_file};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_catalog_1::mcp::catalog::contract::{Audience, PerCall};
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use rt::fs::sync;
use rt::json::{from_value, stringify, to_value};

type World = Rc<ScenarioWorld>;

async fn world() -> World {
    let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    scenario_world(WorkspaceSeed {
        projects: [("jaspersito".to_owned(), names(&["orquester", "orquester-3"])), ("acme".to_owned(), names(&["site", "docs"]))].into(),
        git_accounts: [("jaspersito".to_owned(), "acct-jasper".to_owned()), ("acme".to_owned(), "acct-acme".to_owned())].into(),
    })
    .await
    .unwrap()
}

/// The chat manifest the agent host reads at launch (socket-only route, the host's bearer).
async fn manifest_of(w: &World, thread_id: &str) -> Value {
    let inject = Inject::post(daemon_routes_for_host::SESSION_TOOLS_MANIFEST).header("authorization", HOST_BEARER);
    let res = w.local.inject(inject.json(&json!({ "threadId": thread_id }))).await.unwrap();
    assert_eq!(res.status_code, 200, "{}", res.body());
    res.json().unwrap()
}
fn has(list: &Value, name: &str) -> bool {
    list.as_array().unwrap().iter().any(|entry| entry == name)
}
/// The strings of a JSON list, sorted.
fn sorted(list: impl IntoIterator<Item = Value>) -> Vec<String> {
    let mut list: Vec<_> = list.into_iter().map(|entry| string(&entry)).collect();
    list.sort_unstable();
    list
}
fn rows(list: &Value) -> &[Value] {
    list.as_array().unwrap_or_else(|| panic!("no list: {list}"))
}

#[track_caller]
fn ok(result: &CallToolResult) -> Value {
    assert_ne!(result.is_error, Some(true), "{}", out(result));
    out(result)
}
#[track_caller]
fn refused(result: &CallToolResult, code: &str) -> Value {
    let answer = out(result);
    assert_eq!(result.is_error, Some(true), "expected {code}, got {answer}");
    assert_eq!(answer["code"], code, "{answer}");
    answer
}

/// A chat call that must open no card.
async fn uncarded(w: &World, thread_id: &str, name: &str, args: Value) -> CallToolResult {
    w.uncarded(thread_id, name, args).await.unwrap_or_else(|error| panic!("{thread_id} {name}: {error}"))
}
/// A call of an external client.
async fn external(w: &World, name: &str, args: Value) -> CallToolResult {
    w.external(name, args).await.unwrap()
}
fn answer(answer: Value) -> ToolApprovalAnswer {
    from_value(answer).unwrap()
}
/// A chat call that opens one card, and what came of it; the card as JSON.
struct Carded {
    card: Value,
    result: CallToolResult,
    grant_id: Option<String>,
}
async fn carded(w: &World, thread_id: &str, name: &str, args: Value, given: Value) -> Carded {
    let done = w.carded(thread_id, name, args, answer(given)).await.unwrap_or_else(|error| panic!("{thread_id} {name}: {error}"));
    Carded { card: to_value(&done.card), result: done.result, grant_id: string_of(&to_value(&done.answered)["grantId"]) }
}
fn string_of(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}
fn approve() -> Value {
    json!({ "decision": "approve" })
}
fn deny() -> Value {
    json!({ "decision": "deny" })
}
/// The GUI's request.
async fn user(w: &World, method: &str, url: &str, payload: Option<Value>) -> UserResponse {
    let inject = Inject::new(method, url);
    w.user(match payload {
        Some(payload) => inject.json(&payload),
        None => inject,
    })
    .await
    .unwrap()
}

/// A chat tab in that project. `more` adds to its seed: `agent`, `owner`.
fn add_chat(w: &World, id: &str, project: &str, title: &str, mode: &str) {
    add_chat_with(w, id, project, title, mode, ChatSeed::default());
}
fn add_chat_with(w: &World, id: &str, project: &str, title: &str, mode: &str, more: ChatSeed) {
    let runtime_mode = Some(from_value(json!(mode)).unwrap());
    w.host.add_chat(id, ChatSeed { project: project.to_owned(), title: Some(title.to_owned()), runtime_mode, ..more });
}
fn agent(name: &str) -> ChatSeed {
    ChatSeed { agent: Some(from_value(json!(name)).unwrap()), ..Default::default() }
}
fn owned(run_id: &str, node_id: &str) -> ChatSeed {
    let owner = json!({ "kind": "workflow", "workflowId": "wf-1", "runId": run_id, "nodeId": node_id });
    ChatSeed { owner: Some(from_value(owner).unwrap()), ..Default::default() }
}
/// The tab, as JSON.
fn tab(w: &World, id: &Value) -> Value {
    to_value(&w.host.tab(id.as_str().unwrap()).expect("the tab is open"))
}
fn mode_of(w: &World, id: &Value) -> Value {
    to_value(&w.host.threads.borrow()[id.as_str().unwrap()].runtime_mode)
}
fn set_mode(w: &World, id: &str, mode: &str) {
    w.host.set_mode(id, from_value(json!(mode)).unwrap());
}
fn tabs(w: &World) -> usize {
    w.host.tabs.borrow().len()
}
fn grants(w: &World) -> Vec<Value> {
    w.runtime.tools.snapshot().grants.iter().map(|grant| to_value(grant)).collect()
}
/// `caused_by` of the chat's running turn.
fn caused_by(w: &World, id: &str) -> Value {
    to_value(&w.host.running_turn(id).expect("a running turn"))["causedBy"].clone()
}
fn settle(w: &World, id: &str, reply: &str) {
    w.host.settle(id, reply, SettleOptions::default());
}
/// A scope's projects by those two fields.
fn scope(card: &Value, fields: [&str; 2]) -> Value {
    rows(&card["scope"]["projects"]).iter().map(|project| json!([project[fields[0]], project[fields[1]]])).collect()
}

// (a) Cross-project and cross-workspace sessions (§5.2, ruling S13, §5.3, §5.4)

/// "same workspace: Full access opens it at once; below Full access the user approves or denies a boundary card with no grant"
#[rt::test]
async fn a_same_workspace_project_opens_at_once_only_at_full_access() {
    let w = world().await;
    let (orq, orq3) = (w.project("jaspersito/orquester"), w.project("jaspersito/orquester-3"));
    let in_orq3 = |prompt: &str| json!({ "project": "jaspersito/orquester-3", "prompt": prompt, "reply": "none" });
    add_chat(&w, "full", &orq, "Implement auth", "full-access");
    w.host.user_turn("full", "Open a Codex chat in orquester-3.");
    let ask = json!({ "project": "jaspersito/orquester-3", "agent": "codex", "prompt": "Survey the repo.", "reply": "none" });
    let opened = ok(&uncarded(&w, "full", "create_session", ask).await);
    let id = &opened["sessionId"];
    let shown = tab(&w, id);
    assert_eq!(shown["projectPath"], orq3);
    assert_eq!(shown["refId"], "codex");
    let lineage = &shown["lineage"];
    assert_eq!(json!([lineage["parentThreadId"], lineage["relation"], lineage["agentCreated"]]), json!(["full", "opened", true]));
    assert_eq!(mode_of(&w, id), "full-access", "the caller's own mode by default");
    assert_eq!(w.host.posts_to(&string(id)).len(), 1, "its first turn was posted");

    for mode in ["auto", "auto-accept-edits", "approval-required"] {
        let id = &format!("chat-{mode}");
        add_chat(&w, id, &orq, &format!("Chat in {mode}"), mode);
        w.host.user_turn(id, "Open a chat in orquester-3.");
        let before = tabs(&w);
        let no = json!({ "decision": "deny", "reason": "Not in that project" });
        let denied = carded(&w, id, "create_session", in_orq3("Survey the repo."), no).await;
        assert_eq!(denied.card["kind"], "boundary");
        assert_eq!(denied.card["family"], "cross-project");
        assert_eq!(denied.card["grantOptions"], json!([]), "{mode}: no grant below Full access");
        assert_match!(denied.card["title"], r"jaspersito\/orquester-3");
        let named = json!([[orq, "JasperDev (GitHub)"], [orq3, "JasperDev (GitHub)"]]);
        assert_eq!(scope(&denied.card, ["path", "gitAccountLabel"]), named);
        let denied_out = refused(&denied.result, "APPROVAL_DENIED");
        assert_match!(denied_out["message"], "Not in that project");
        assert_eq!(denied_out["toolApproval"]["outcome"], "denied");
        assert_eq!(tabs(&w), before, "{mode}: nothing opened on a deny");

        let created = ok(&carded(&w, id, "create_session", in_orq3("Survey the repo."), approve()).await.result);
        assert_eq!(created["toolApproval"]["outcome"], "approved");
        assert_eq!(tab(&w, &created["sessionId"])["projectPath"], orq3);
        assert_eq!(mode_of(&w, &created["sessionId"]), mode, "{mode}: the opened chat runs no broader than its opener");
        // A broader mode for the new chat is refused before any card (never broader, §5.3), in every mode below Full access.
        let ask = json!({ "prompt": "x", "runtimeMode": "full-access", "reply": "none" });
        let broader = refused(&uncarded(&w, id, "create_session", ask).await, "PERMISSION_DENIED");
        assert_match!(broader["message"], "full-access");
    }
    // A grant offered to nobody is honoured for nobody: an approve naming one is refused 400 and the card stays open.
    add_chat(&w, "sup", &orq, "Supervised", "approval-required");
    w.host.user_turn("sup", "again");
    let pending = w.chat("sup", "create_session", in_orq3("Survey."));
    let card = w.card_for(&pending, "create_session").await.unwrap();
    let bad = w.answer(&card, &answer(json!({ "decision": "approve", "grant": "chat" }))).await.unwrap();
    assert_eq!(bad.status, 400);
    assert_eq!(w.answer(&card, &answer(deny())).await.unwrap().status, 200);
    refused(&pending.await.unwrap(), "APPROVAL_DENIED");
    assert_eq!(grants(&w).len(), 0, "no grant was ever recorded");
    w.close().await.unwrap();
}

/// "another workspace: a card in every mode naming both git identities; Full access may grant it for this chat and that one project only, honoured
/// only while Full access"
#[rt::test]
async fn a_another_workspace_cards_in_every_mode_and_a_grant_covers_one_project() {
    let w = world().await;
    let (site, orq3) = (w.project("acme/site"), w.project("jaspersito/orquester-3"));
    let ask = |project: &str| json!({ "project": project, "prompt": "x", "reply": "none" });
    // A chat in workspace acme opens a session in jaspersito/orquester-3.
    add_chat(&w, "acme-chat", &site, "Site work", "full-access");
    w.host.user_turn("acme-chat", "Open a chat in jaspersito/orquester-3.");
    let port = json!({ "project": "jaspersito/orquester-3", "agent": "codex", "runtimeMode": "auto", "prompt": "Port the fix.", "reply": "none" });
    let first = carded(&w, "acme-chat", "create_session", port, json!({ "decision": "approve", "grant": "chat" })).await;
    assert_eq!(first.card["kind"], "boundary");
    assert_eq!(first.card["family"], "cross-project");
    assert_eq!(first.card["grantOptions"], json!(["chat"]), "Full access: grantable for this chat");
    let both = json!([["acme", "Acme Bot (GitHub)"], ["jaspersito", "JasperDev (GitHub)"]]);
    assert_eq!(scope(&first.card, ["workspace", "gitAccountLabel"]), both, "both identities named");
    assert!(first.grant_id.is_some_and(|id| !id.is_empty()), "the grant was recorded");
    let created = ok(&first.result);
    assert_eq!(tab(&w, &created["sessionId"])["projectPath"], orq3);
    assert_eq!(mode_of(&w, &created["sessionId"]), "auto");
    let recorded = grants(&w);
    assert_eq!(recorded.len(), 1);
    let grant = &recorded[0];
    let fields = json!([grant["family"], grant["scope"], grant["threadId"], grant["targetProjectPath"]]);
    assert_eq!(fields, json!(["cross-project", "chat", "acme-chat", orq3]));

    // The grant covers the next session in that project, without a card…
    let docs = json!({ "project": "jaspersito/orquester-3", "prompt": "And the docs.", "reply": "none" });
    let again = ok(&uncarded(&w, "acme-chat", "create_session", docs).await);
    assert_eq!(again["toolApproval"]["outcome"], "granted");
    assert_eq!(tab(&w, &again["sessionId"])["projectPath"], orq3);
    // …but not another project of that workspace,
    let other = carded(&w, "acme-chat", "create_session", ask("jaspersito/orquester"), deny()).await;
    assert_eq!(other.card["grantOptions"], json!(["chat"]));
    refused(&other.result, "APPROVAL_DENIED");
    // …nor another chat,
    add_chat(&w, "acme-2", &site, "Second", "full-access");
    w.host.user_turn("acme-2", "go");
    refused(&carded(&w, "acme-2", "create_session", ask("jaspersito/orquester-3"), deny()).await.result, "APPROVAL_DENIED");
    // …and once the user narrows the chat to Auto it is no longer honoured, nor offered.
    set_mode(&w, "acme-chat", "auto");
    let narrowed = carded(&w, "acme-chat", "create_session", ask("jaspersito/orquester-3"), deny()).await;
    assert_eq!(narrowed.card["grantOptions"], json!([]));
    refused(&narrowed.result, "APPROVAL_DENIED");

    // The user revokes the grant from Settings › Agent tools: back to a card at Full access.
    set_mode(&w, "acme-chat", "full-access");
    let url = format!("/api/agent-tools/grants/{}", string(&grant["id"]));
    assert_eq!(user(&w, "DELETE", &url, None).await.status, 204);
    refused(&carded(&w, "acme-chat", "create_session", ask("jaspersito/orquester-3"), deny()).await.result, "APPROVAL_DENIED");
    // An agent cannot revoke or write settings itself: only a person.
    let itself = json!({ "kind": "agent", "threadId": "acme-chat", "projectPath": site, "agent": "claude", "title": "Site work" });
    let options = DaemonRequestOptions { principal: Some(from_value(itself).unwrap()), ..Default::default() };
    assert_eq!(w.internal_api.request(DaemonMethod::Delete, "/api/agent-tools/grants", options).await.unwrap().status, 403);
    w.close().await.unwrap();
}

/// "another workspace below Full access: every mode cards with no grant; a planning chat's caused turn plans; a workflow-owned chat is refused without
/// a card"
#[rt::test]
async fn a_another_workspace_below_full_access_planning_and_workflow_owned() {
    let w = world().await;
    let site = w.project("acme/site");
    let ask = |prompt: &str| json!({ "project": "jaspersito/orquester-3", "prompt": prompt, "reply": "none" });
    for mode in ["auto", "approval-required"] {
        add_chat(&w, mode, &site, mode, mode);
        w.host.user_turn(mode, "go");
        let Carded { card, result, .. } = carded(&w, mode, "create_session", ask("x"), approve()).await;
        assert_eq!(card["family"], "cross-project");
        assert_eq!(card["grantOptions"], json!([]));
        assert_eq!(mode_of(&w, &ok(&result)["sessionId"]), mode);
    }
    // Planning (§5.2, §5.3): the turn-causing Act is allowed (here through the card) and its first turn plans too.
    add_chat(&w, "planner", &site, "Planner", "full-access");
    w.host.user_plan_turn("planner", "Plan the port.");
    let planned = carded(&w, "planner", "create_session", ask("Plan it there."), approve()).await;
    let planned_id = string(&ok(&planned.result)["sessionId"]);
    assert_eq!(w.host.posts_to(&planned_id)[0]["interactionMode"], "plan", "plan carries on");
    // Codex has no plan mode: refused before any tab opens (§5.3).
    let before = tabs(&w);
    let codex = json!({ "agent": "codex", "prompt": "Plan it.", "reply": "none" });
    refused(&uncarded(&w, "planner", "create_session", codex).await, "PERMISSION_DENIED");
    assert_eq!(tabs(&w), before);
    // A workflow-owned chat never acts in another project, in any mode, and never sees a card (§5.4).
    add_chat_with(&w, "wf-owned", &site, "Nightly", "full-access", owned("run-1", "agent"));
    w.host.user_turn("wf-owned", "go");
    let refusal = refused(&uncarded(&w, "wf-owned", "create_session", ask("x")).await, "PERMISSION_DENIED");
    assert_match!(refusal["message"], "automated workflow");
    // Its own project still works (Act, own project).
    ok(&uncarded(&w, "wf-owned", "create_session", json!({ "prompt": "Local helper.", "reply": "none" })).await);
    w.close().await.unwrap();
}

/// "external callers: address validation only — any project, no card, Full access by default; chat-only fields refused"
#[rt::test]
async fn a_external_callers_get_address_validation_only() {
    let w = world().await;
    let before = w.cards.opened().len();
    let ask = json!({ "project": "jaspersito/orquester-3", "agent": "codex", "prompt": "Survey.", "reply": "none" });
    let created = ok(&external(&w, "create_session", ask).await);
    let id = &created["sessionId"];
    assert_eq!(tab(&w, id)["projectPath"], w.project("jaspersito/orquester-3"));
    assert_eq!(mode_of(&w, id), "full-access");
    assert_eq!(tab(&w, id).get("lineage"), None, "an external session is nobody's child");
    ok(&external(&w, "create_session", json!({ "project": "acme/site", "agent": "claude", "prompt": "Survey.", "reply": "none" })).await);
    assert_eq!(w.cards.opened().len(), before, "no card for an external caller");
    // An external turn carries no exchange (a fresh one, §13).
    assert_eq!(w.host.posts_to(&string(id))[0].get("causedBy"), None);
    for (args, code) in [
        (json!({ "project": "acme/site", "agent": "claude", "prompt": "x", "delegate": true }), "INVALID_ARGUMENT"),
        (json!({ "project": "acme/site", "agent": "claude", "prompt": "x", "reply": "notify" }), "INVALID_ARGUMENT"),
        (json!({ "agent": "claude", "prompt": "x" }), "INVALID_ARGUMENT"),
        (json!({ "project": "nope/none", "agent": "claude", "prompt": "x" }), "PROJECT_NOT_FOUND"),
    ] {
        refused(&external(&w, "create_session", args).await, code);
    }
    w.close().await.unwrap();
}

// §14.2.11: reads across projects and workspaces (§5.2 read classes, ruling S13, §13 a/b)

/// "other-workspace metadata cards below Full access; same-workspace metadata is free and content needs Auto; list_projects only counts other
/// workspaces"
#[rt::test]
async fn reads_across_projects_and_workspaces() {
    let w = world().await;
    let orq = w.project("jaspersito/orquester");
    add_chat(&w, "site-chat", &w.project("acme/site"), "Site chat", "full-access");
    w.host.user_turn("site-chat", "hello");
    settle(&w, "site-chat", "The site's secret plan.");
    add_chat(&w, "orq3-chat", &w.project("jaspersito/orquester-3"), "Sibling", "full-access");
    w.host.user_turn("orq3-chat", "hello");
    settle(&w, "orq3-chat", "Sibling reply text.");
    add_chat(&w, "sup", &orq, "Supervised", "approval-required");
    add_chat(&w, "auto", &orq, "Auto", "auto");
    add_chat(&w, "full", &orq, "Full", "full-access");

    // Other workspace, metadata: a card below Full access (S13), free at Full access.
    let meta = carded(&w, "auto", "list_sessions", json!({ "project": "acme/site" }), deny()).await;
    assert_eq!(meta.card["family"], "cross-workspace-read");
    assert_eq!(meta.card["kind"], "boundary");
    refused(&meta.result, "APPROVAL_DENIED");
    let allowed = carded(&w, "sup", "get_session", json!({ "sessionId": "site-chat" }), approve()).await;
    assert_eq!(allowed.card["family"], "cross-workspace-read");
    ok(&allowed.result);
    ok(&uncarded(&w, "full", "list_sessions", json!({ "project": "acme/site" })).await);
    ok(&uncarded(&w, "full", "read_transcript", json!({ "sessionId": "site-chat" })).await);

    // Same workspace: metadata free in every mode; content free from Auto, a card below.
    let sibling = || json!({ "sessionId": "orq3-chat" });
    let detail = ok(&uncarded(&w, "sup", "get_session", sibling()).await);
    assert_eq!(detail["contentOmitted"], true, "no content rights below Auto: content omitted, never carded (§13 a)");
    assert!(!stringify(&detail).contains("Sibling reply text"), "{detail}");
    let read = carded(&w, "sup", "read_transcript", sibling(), approve()).await;
    assert_eq!(read.card["family"], "cross-project-read");
    assert_match!(stringify(&ok(&read.result)), "Sibling reply text");
    assert_match!(stringify(&ok(&uncarded(&w, "auto", "read_transcript", sibling()).await)), "Sibling reply text");

    // list_projects below Full access: its own workspace fully, other workspaces only counted (no card).
    let listed = ok(&uncarded(&w, "auto", "list_projects", json!({})).await);
    let projects = rows(&listed["projects"]);
    let named = projects.iter().map(|project| json!(format!("{}/{}", string(&project["workspace"]), string(&project["name"]))));
    assert_eq!(sorted(named), ["jaspersito/orquester", "jaspersito/orquester-3"]);
    assert_eq!(listed["excludedWorkspaces"], json!([{ "workspace": "acme", "projectCount": 2 }]));
    let current = projects.iter().find(|project| project["current"] == true).expect("a current project");
    assert_eq!(current["name"], "orquester");
    let clone = projects.iter().find(|project| project["name"] == "orquester-3").unwrap();
    assert_eq!(clone["sameRepo"], true, "sibling clones share a repoId (S10)");
    let identity = json!({ "label": "JasperDev (GitHub)", "login": "jasperdev", "provider": "github" });
    assert_eq!(listed["workspaces"], json!([{ "name": "jaspersito", "gitAccount": identity }]));
    // Naming the other workspace asks; Full access sees everything.
    refused(&carded(&w, "auto", "list_projects", json!({ "workspace": "acme" }), deny()).await.result, "APPROVAL_DENIED");
    let all = ok(&uncarded(&w, "full", "list_projects", json!({})).await);
    assert_eq!(rows(&all["projects"]).len(), 4);
    assert_eq!(all.get("excludedWorkspaces"), None);
    // search_sessions project:"all" below Full access narrows instead of carding (§13 b).
    let search = async |chat: &str, query: &str| ok(&uncarded(&w, chat, "search_sessions", json!({ "query": query, "project": "all" })).await);
    let hits = |found: &Value| -> Vec<String> { rows(&found["hits"]).iter().map(|hit| string(&hit["sessionId"])).collect() };
    let found = search("auto", "reply").await;
    assert_eq!(found["searched"], "workspace");
    assert_eq!(found["excludedProjects"], 1, "acme/site, the one other project with chats");
    assert_eq!(hits(&found), ["orq3-chat"], "the other workspace's hit is dropped");
    let own = search("sup", "secret").await;
    assert_eq!(own["searched"], "own-project");
    assert_eq!(own["hits"], json!([]));
    assert_eq!(hits(&search("full", "secret plan").await), ["site-chat"]);
    w.close().await.unwrap();
}

// (b) A skill through the agent profile (§6 Admin, §7.1, §7.6 never grantable)

/// "advertised to a fresh chat → Admin card (no grant even at Full access) → SKILL.md equals the card; Supervised cards too; planning and
/// workflow-owned refused; external writes without a card"
#[rt::test]
async fn b_edit_agent_profile_is_an_admin_card_and_writes_what_it_showed() {
    let w = world().await;
    let orq = w.project("jaspersito/orquester");
    add_chat(&w, "claude", &orq, "Release prep", "full-access");
    w.host.user_turn("claude", "Add a release-notes skill to Claude Code.");
    let args = json!({ "agent": "claude", "reason": "The user asked for a release-notes skill.", "changes": [{ "action": "create", "skill": {
        "name": "release-notes", "frontmatter": { "description": "Draft release notes from merged PRs" },
        "body": "# Release notes\n\n1. List merged PRs.\n2. Group them by area.\n",
    } }] });

    let launched = manifest_of(&w, "claude").await;
    assert!(has(&launched["tools"], "edit_agent_profile"));
    assert!(!has(&launched["tools"], "request_toolset"));
    let toolset = json!({ "toolset": "agent-profile-editing", "reason": "x" });
    refused(&uncarded(&w, "claude", "request_toolset", toolset).await, "TOOL_NOT_FOUND");

    // A person may not grant it: an approve naming a grant is refused 400, the card stays pending.
    let pending = w.chat("claude", "edit_agent_profile", args);
    let open = w.card_for(&pending, "edit_agent_profile").await.unwrap();
    let card = to_value(&open);
    assert_eq!(card["kind"], "admin");
    assert_eq!(card["family"], "agent-profile");
    assert_eq!(card["grantOptions"], json!([]), "agent-profile is never grantable, even at Full access");
    assert_match!(card["title"], "release-notes.*Claude Code");
    assert_eq!(card["reason"], "The user asked for a release-notes skill.");
    assert_eq!(w.answer(&open, &answer(json!({ "decision": "approve", "grant": "chat" }))).await.unwrap().status, 400);
    // The whole preview the GUI's "View all" opens: the code section is the file to be written.
    let detail = user(&w, "GET", &agent_chat_routes::tool_approval("claude", &open.approval_id), None).await;
    assert_eq!(detail.status, 200);
    let shown = rows(&detail.body["approval"]["sections"]).iter().find(|section| section["kind"] == "code").expect("a code section");
    assert_eq!(w.answer(&open, &answer(approve())).await.unwrap().status, 200);
    let done = ok(&pending.await.unwrap());
    assert_eq!(done["toolApproval"]["outcome"], "approved");
    let file = join(&[&w.homes.claude_dir, "skills", "release-notes", "SKILL.md"]);
    assert_eq!(shown["text"], sync::read_file_to_string(&file).unwrap(), "the written file equals the card");
    let in_profile = async |id: &str| w.agent_profile.snapshot(AgentProfileAgentId::Claude).await.unwrap().items.iter().any(|item| item.id == id);
    assert!(in_profile("skill:release-notes").await);
    assert_eq!(grants(&w).len(), 0);

    // A Supervised chat gets the same Admin card (ruling S1: no mode gate); denying writes nothing.
    add_chat(&w, "sup", &orq, "Supervised", "approval-required");
    w.host.user_turn("sup", "Add another skill.");
    let other = || {
        let skill = json!({ "name": "triage", "frontmatter": { "description": "Triage issues" }, "body": "Triage.\n" });
        json!({ "agent": "claude", "changes": [{ "action": "create", "skill": skill }] })
    };
    let sup_denied = carded(&w, "sup", "edit_agent_profile", other(), json!({ "decision": "deny", "reason": "Not this one" })).await;
    assert_eq!(sup_denied.card["kind"], "admin");
    assert_eq!(sup_denied.card["grantOptions"], json!([]));
    refused(&sup_denied.result, "APPROVAL_DENIED");
    assert!(!in_profile("skill:triage").await, "nothing written on a deny");

    // Planning: Admin is refused outright (no card); a workflow-owned chat gets ADMIN_NOT_AVAILABLE.
    w.host.user_plan_turn("claude", "Plan more skills.");
    let planning = refused(&uncarded(&w, "claude", "edit_agent_profile", other()).await, "PERMISSION_DENIED");
    assert_match!(planning["message"], "planning");
    add_chat_with(&w, "wf", &orq, "Nightly", "full-access", owned("r-1", "a"));
    w.host.user_turn("wf", "go");
    refused(&uncarded(&w, "wf", "edit_agent_profile", other()).await, "ADMIN_NOT_AVAILABLE");

    // External: full trust: no card, written at once.
    let before = w.cards.opened().len();
    ok(&external(&w, "edit_agent_profile", other()).await);
    assert_eq!(w.cards.opened().len(), before);
    assert!(in_profile("skill:triage").await);
    w.close().await.unwrap();
}

// (c) Saved prompts (§4.1 "Saved prompts", D-16, §7.6)

/// "create global + project prompts (no card, stamped as the agent's, unpinnable); edit the agent's (no card) vs the user's (card, grantable at Full
/// access); a workflow-referenced one cards as workflows, never grantable"
#[rt::test]
async fn c_the_agents_prompts_are_act_the_users_admin_a_workflows_code() {
    let w = world().await;
    let orq = w.project("jaspersito/orquester");
    let edit = "update_saved_prompts";
    let body_of = |id: &str| w.saved_prompts.get(id).map(|prompt| prompt.body);
    add_chat(&w, "claude", &orq, "Prompt librarian", "full-access");
    w.host.user_turn("claude", "Save two prompts for me.");
    // Nothing to turn on first: the chat's Tools chip has no toolset switch (the route is gone).
    let toolsets = json!({ "toolsets": { "notes": true } });
    assert_eq!(user(&w, "PUT", "/api/sessions/claude/agent-tools", Some(toolsets)).await.status, 404);

    let checklist =
        json!({ "action": "create", "global": true, "title": "Release checklist", "body": "Check {project} on {branch}.", "tags": ["release"] });
    let global = ok(&uncarded(&w, "claude", edit, checklist).await)["prompt"].take();
    assert_eq!(global["scope"], "global");
    assert_eq!(global["createdBy"], json!({ "kind": "agent", "threadId": "claude", "agent": "claude", "title": "Prompt librarian" }));
    let review = json!({ "action": "create", "title": "Review auth", "body": "Review the auth module." });
    let project = ok(&uncarded(&w, "claude", edit, review).await)["prompt"].take();
    assert_eq!(project["scope"], "project");
    assert_eq!(project["projectPath"], orq);
    let (global_id, project_id) = (string(&global["id"]), string(&project["id"]));
    // Persisted, as the right rail lists them (the "by Claude" badge reads createdBy).
    let stored = to_value(&w.saved_prompts.get(&project_id).unwrap());
    assert_eq!(stored["createdBy"]["kind"], "agent");
    assert_eq!(to_value(&w.saved_prompts.get(&global_id).unwrap())["projectPath"], Value::Null);
    // Chats cannot pin; the daemon refuses pinning an agent-made prompt to anyone but the user.
    refused(&uncarded(&w, "claude", edit, json!({ "action": "update", "id": project_id, "pinned": true })).await, "INVALID_ARGUMENT");
    let pin = json!({ "action": "update", "id": project_id, "project": "jaspersito/orquester", "pinned": true });
    refused(&external(&w, edit, pin).await, "AGENT_PROMPT_PIN_REFUSED");
    assert!(!w.saved_prompts.get(&project_id).unwrap().pinned);
    let pinned = user(&w, "PUT", &format!("/api/saved-prompts/{project_id}"), Some(json!({ "pinned": true }))).await;
    assert_eq!(pinned.status, 200, "the user pins it explicitly");

    // The agent edits its own prompt: Act, no card.
    let dated = "Check {project} on {branch} and {date}.";
    ok(&uncarded(&w, "claude", edit, json!({ "action": "update", "id": global_id, "body": dated })).await);
    assert_eq!(body_of(&global_id).as_deref(), Some(dated));

    // A prompt the USER made: Admin `saved-prompts`, with the diff; grantable for this chat at Full access.
    let standup = json!({ "title": "My standup", "body": "Summarise yesterday.", "projectPath": null });
    let mine = user(&w, "POST", "/api/saved-prompts", Some(standup)).await;
    assert_eq!(mine.status, 201, "{}", mine.body);
    assert_eq!(mine.body.get("createdBy"), None);
    let mine = string(&mine.body["id"]);
    let extend = json!({ "action": "update", "id": mine, "body": "Summarise yesterday and today.", "reason": "Asked to extend it." });
    let extended = carded(&w, "claude", edit, extend, json!({ "decision": "approve", "grant": "chat" })).await;
    assert_eq!(extended.card["kind"], "admin");
    assert_eq!(extended.card["family"], "saved-prompts");
    assert_eq!(extended.card["grantOptions"], json!(["chat"]));
    let sections = stringify(&extended.card["sections"]);
    assert_match!(sections, r"\+Summarise yesterday and today\.");
    assert_match!(sections, "Created by you");
    ok(&extended.result);
    assert_eq!(body_of(&mine).as_deref(), Some("Summarise yesterday and today."));
    // The grant covers the next edit of a user prompt in this chat.
    ok(&uncarded(&w, "claude", edit, json!({ "action": "update", "id": mine, "title": "Standup" })).await);
    assert_eq!(w.saved_prompts.get(&mine).unwrap().title, "Standup");
    // An Auto chat gets the card without a grant option; denying leaves the prompt as it was.
    add_chat(&w, "auto", &orq, "Auto", "auto");
    w.host.user_turn("auto", "edit");
    let auto_edit = carded(&w, "auto", edit, json!({ "action": "delete", "id": mine }), deny()).await;
    assert_eq!(auto_edit.card["grantOptions"], json!([]));
    refused(&auto_edit.result, "APPROVAL_DENIED");
    assert!(w.saved_prompts.get(&mine).is_some(), "not deleted");

    // A prompt a workflow's agent block references is workflow code: Admin `workflows`, named workflows, never grantable.
    let nightly = json!({
        "name": "Nightly review", "project": { "kind": "existing", "projectPath": orq },
        "nodes": [
            { "type": "trigger.manual", "name": "Go" },
            { "type": "agent", "name": "Review", "config": { "prompt": { "kind": "saved", "promptId": project_id } } },
        ],
        "edges": [{ "source": "Go", "target": "Review" }],
    });
    let workflow = user(&w, "POST", "/api/workflows", Some(nightly)).await;
    assert!(workflow.status < 300, "{}", workflow.body);
    let longer = "Review the auth module, then the session module.";
    let referenced = carded(&w, "claude", edit, json!({ "action": "update", "id": project_id, "body": longer }), approve()).await;
    assert_eq!(referenced.card["kind"], "admin");
    assert_eq!(referenced.card["family"], "workflows");
    assert_eq!(referenced.card["grantOptions"], json!([]), "a workflow-referenced prompt is never grantable");
    assert_match!(stringify(&referenced.card["sections"]), "Nightly review");
    ok(&referenced.result);
    assert_eq!(body_of(&project_id).as_deref(), Some(longer));
    // Even the chat's saved-prompts grant does not cover it: the next edit cards again.
    let rename = json!({ "action": "update", "id": project_id, "title": "Renamed" });
    refused(&carded(&w, "claude", edit, rename, deny()).await.result, "APPROVAL_DENIED");
    w.close().await.unwrap();
}

/// "createdBy is named only for the caller itself and chats of its workspace; another workspace's, or an unknown thread, reads as its kind"
#[rt::test]
async fn a_global_prompts_creator_is_named_only_in_its_workspace() {
    let w = world().await;
    let (site, docs, orq) = (w.project("acme/site"), w.project("acme/docs"), w.project("jaspersito/orquester"));
    add_chat(&w, "maker", &site, "Maker", "auto");
    add_chat(&w, "neighbour", &docs, "Neighbour", "auto");
    add_chat(&w, "stranger", &orq, "Stranger", "auto");
    add_chat(&w, "wide", &orq, "Wide", "full-access");
    for id in ["maker", "neighbour", "stranger", "wide"] {
        w.host.user_turn(id, "Look at the prompts.");
    }
    let shared = json!({ "action": "create", "global": true, "title": "Shared checklist", "body": "Check it." });
    let made = string(&ok(&uncarded(&w, "maker", "update_saved_prompts", shared).await)["prompt"]["id"]);
    // A global prompt whose creating chat no open tab names any more.
    let gone = json!({ "kind": "agent", "threadId": "ghost-thread", "projectPath": "", "agent": "codex", "title": "Gone chat" });
    let ghost = json!({ "title": "Ghost's", "body": "b", "projectPath": null });
    let ghost = w.saved_prompts.create(&ghost, &from_value(gone).unwrap()).await.unwrap().id;
    let creator_of = async |thread_id: &str, id: &str| {
        let listed = ok(&uncarded(&w, thread_id, "list_saved_prompts", json!({})).await);
        rows(&listed["prompts"]).iter().find(|row| row["id"] == id).expect("the prompt is listed")["createdBy"].clone()
    };
    let full = json!({ "kind": "agent", "threadId": "maker", "agent": "claude", "title": "Maker" });
    let kind = json!({ "kind": "agent" });
    assert_eq!(creator_of("maker", &made).await, full, "the caller itself");
    assert_eq!(creator_of("neighbour", &made).await, full, "a chat of the caller's workspace");
    assert_eq!(creator_of("stranger", &made).await, kind, "another workspace's chat");
    assert_eq!(creator_of("wide", &made).await, full, "Full access");
    assert_eq!(creator_of("neighbour", &ghost).await, kind, "an unknown thread counts as another workspace");
    assert_eq!(creator_of("wide", &ghost).await["title"], "Gone chat");
    // The update's result row follows the same rule.
    let twice = json!({ "action": "update", "id": made, "body": "Check it twice." });
    let edited = ok(&uncarded(&w, "stranger", "update_saved_prompts", twice).await)["prompt"].take();
    assert_eq!(edited["createdBy"], kind);
    w.close().await.unwrap();
}

/// "a repository prompt whose only checkout was deleted: the create card shows its body in full and pins it, never as missing"
#[rt::test]
async fn a_repository_prompt_whose_checkout_was_deleted_is_shown_in_full() {
    let w = world().await;
    let (orq, clone) = (w.project("jaspersito/orquester"), w.project("jaspersito/orquester-3"));
    // Only orquester-3 is a checkout of the repository; orquester is a plain folder.
    rt::process::exec_file("git", &["init", "-q", &clone], Default::default()).await.unwrap();
    let remote = ["-C", &clone, "remote", "add", "origin", "git@github.com:jaspersito/orquester.git"];
    rt::process::exec_file("git", &remote, Default::default()).await.unwrap();
    let shared = json!({ "title": "Shared review", "body": "Review {diff} for the release.", "projectPath": clone });
    let created = user(&w, "POST", "/api/saved-prompts", Some(shared)).await;
    assert_eq!(created.status, 201, "{}", created.body);
    assert_eq!(created.body["repoKey"], "github.com/jaspersito/orquester");
    let id = string(&created.body["id"]);
    rt::fs::rm(&clone, rt::fs::RmOptions::RECURSIVE_FORCE).await.unwrap();
    // No current checkout lists it any more; the engine still renders it by id.
    let listed = w.saved_prompts.list(Some(&orq), Default::default()).await.unwrap();
    assert!(!listed.prompts.iter().any(|prompt| prompt.id == id));
    assert_eq!(w.saved_prompts.get(&id).unwrap().body, "Review {diff} for the release.");

    add_chat(&w, "claude", &orq, "Automate", "full-access");
    w.host.user_turn("claude", "Automate the release review.");
    let definition = json!({
        "name": "Release review",
        "project": { "kind": "existing", "project": "jaspersito/orquester" },
        "nodes": [
            { "type": "trigger.manual", "name": "Go" },
            { "type": "agent", "name": "Review", "config": { "prompt": { "kind": "saved", "promptId": id } } },
        ],
        "edges": [{ "source": "Go", "target": "Review" }],
    });
    let card = carded(&w, "claude", "create_workflow", definition, approve()).await;
    let sections = stringify(&card.card["sections"]);
    assert_match!(sections, r#"Saved prompt \\"Shared review\\""#);
    assert_match!(sections, r"Review \{diff\} for the release\.");
    assert!(!sections.contains("does not exist"), "{sections}");
    // The pins the card took verify against the same lookup: the create runs.
    ok(&card.result);
    w.close().await.unwrap();
}

// (d) Workflows under one chat grant (§4.1 "Workflows", §7.2 revisions, §7.6 grants, rulings)

/// "the grant made on the create card covers every later call in that chat; a user-made sub-workflow it does not cover forces a card"
#[rt::test]
async fn d_one_chat_grant_covers_the_workflows_whole_life() {
    let w = world().await;
    let orq = w.project("jaspersito/orquester");
    add_chat(&w, "claude", &orq, "Automate", "full-access");
    w.host.user_turn("claude", "Automate the build check.");
    let call = async |name: &str, args: Value| ok(&uncarded(&w, "claude", name, args).await);
    let revision_of = |answer: &Value| rt::json::int(&answer["revision"]).unwrap();
    let service = &w.workflows.service;

    // A dry run validates (Read): no card, nothing saved.
    let definition = json!({
        "name": "Build check",
        "project": { "kind": "existing", "project": "jaspersito/orquester" },
        "nodes": [
            { "type": "trigger.manual", "name": "Go" },
            { "type": "shell", "name": "Check", "config": { "script": "echo building; echo 'error: missing lockfile' >&2; exit 3" } },
        ],
        "edges": [{ "source": "Go", "target": "Check" }],
    });
    let with = |name: &str, value: Value| {
        let mut definition = definition.clone();
        definition[name] = value;
        definition
    };
    let dry = call("create_workflow", with("dryRun", json!(true))).await;
    assert_eq!(dry["valid"], true, "{}", dry["problems"]);
    assert_eq!(service.list().len(), 0);

    // create: Admin card, family workflows, grantable for this chat; the user approves with the grant.
    let asked = with("reason", json!("The user asked to automate the build check."));
    let created = carded(&w, "claude", "create_workflow", asked, json!({ "decision": "approve", "grant": "chat" })).await;
    assert_eq!(created.card["kind"], "admin");
    assert_eq!(created.card["family"], "workflows");
    assert_eq!(created.card["grantOptions"], json!(["chat"]));
    assert_match!(created.card["title"], "Build check");
    assert_match!(stringify(&created.card["sections"]), "missing lockfile"); // the card shows the script that will run
    let wf = ok(&created.result);
    let id = &string(&wf["workflowId"]);
    assert!(!service.get(id).unwrap().enabled, "created disabled");
    let workflows_grant = || grants(&w).into_iter().find(|grant| grant["family"] == "workflows").expect("a workflows grant");
    let grant = workflows_grant();
    assert_eq!(grant["scope"], "chat");
    assert_eq!(grant["threadId"], "claude");
    assert_eq!(grant["workflowIds"], json!([id]), "the new workflow joined the grant");

    // modify, enable: no card (the grant), persisted.
    let update = async |revision: i64, ops: Value| call("update_workflow", json!({ "workflowId": id, "revision": revision, "ops": ops })).await;
    let renamed = update(revision_of(&wf), json!([{ "op": "set_name", "name": "Build check (CI)" }])).await;
    assert_eq!(renamed["toolApproval"]["outcome"], "granted");
    let mut revision = revision_of(&update(revision_of(&renamed), json!([{ "op": "set_enabled", "enabled": true }])).await);
    assert!(service.get(id).unwrap().enabled);
    assert_eq!(service.get(id).unwrap().name, "Build check (CI)");

    // run at a stale revision: refused before anything runs (the run route pins the revision).
    let stale = json!({ "workflowId": id, "revision": revision - 1, "wait": true });
    refused(&uncarded(&w, "claude", "run_workflow", stale).await, "REVISION_CONFLICT");
    assert_eq!(call("get_workflow_runs", json!({ "workflowId": id })).await["runs"], json!([]), "nothing ran");
    // run and wait: the shell block fails.
    let failed = call("run_workflow", json!({ "workflowId": id, "revision": revision, "wait": true, "timeoutSeconds": 120 })).await;
    assert_eq!(failed["finished"], true);
    assert_eq!(failed["run"]["status"], "failed");
    let run_id = &failed["run"]["runId"];
    // watch / inspect / debug: the run list, the run, the failing block's stderr.
    let runs = call("get_workflow_runs", json!({ "workflowId": id })).await;
    assert_eq!(rows(&runs["runs"]).iter().map(|run| &run["runId"]).collect::<Vec<_>>(), [run_id]);
    let inspected = call("get_workflow_runs", json!({ "runId": run_id })).await;
    assert_eq!(inspected["run"]["status"], "failed");
    let stderr = call("get_workflow_runs", json!({ "runId": run_id, "nodeId": "Check", "log": "stderr" })).await;
    assert_match!(stringify(&stderr), "missing lockfile");
    let stdout = call("get_workflow_runs", json!({ "runId": run_id, "nodeId": "Check", "log": "stdout" })).await;
    assert_match!(stringify(&stdout), "building");

    // fix, run without waiting, then watch it to the end (bus-driven wait).
    let fix = json!([{ "op": "update_node", "node": "Check", "set": { "config": { "script": "echo build ok" } } }]);
    revision = revision_of(&update(revision, fix).await);
    let started = call("run_workflow", json!({ "workflowId": id, "revision": revision })).await;
    let watched = call("get_workflow_runs", json!({ "runId": started["runId"], "waitSeconds": 120 })).await;
    assert_eq!(watched["run"]["status"], "succeeded", "{watched}");
    let output = call("get_workflow_runs", json!({ "runId": started["runId"], "nodeId": "Check" })).await;
    assert_match!(stringify(&output["output"]), "build ok");

    // disable, enable: still no card.
    for enabled in [false, true] {
        revision = revision_of(&update(revision, json!([{ "op": "set_enabled", "enabled": enabled }])).await);
        assert_eq!(service.get(id).unwrap().enabled, enabled);
    }

    // A sub-workflow the grant does not cover: the user's own workflow, called from the agent's.
    let notify = json!({
        "name": "Notify team", "project": { "kind": "existing", "projectPath": orq },
        "nodes": [
            { "type": "trigger.manual", "name": "Start" },
            { "type": "code", "name": "Say", "config": { "source": "export default () => ({ said: 'hi' })" } },
        ],
        "edges": [{ "source": "Start", "target": "Say" }],
    });
    let users = user(&w, "POST", "/api/workflows", Some(notify)).await;
    assert!(users.status < 300, "{}", users.body);
    let child_id = &string(&users.body["workflow"]["id"]);
    let ops = json!([
        { "op": "add_node", "node": { "type": "workflow", "name": "Notify", "config": { "workflowId": child_id } } },
        { "op": "connect", "source": "Check", "target": "Notify" },
    ]);
    let add_child = carded(&w, "claude", "update_workflow", json!({ "workflowId": id, "revision": revision, "ops": ops }), approve()).await;
    assert_eq!(add_child.card["family"], "workflows");
    assert_match!(stringify(&add_child.card["sections"]), "Notify team"); // the card names the workflow it would start calling
    revision = revision_of(&ok(&add_child.result));
    assert_eq!(workflows_grant()["workflowIds"], json!([id]), "approving once never widens the grant");
    // Running it now cards too (the child is not covered); approved once, the run includes the child's.
    let run = json!({ "workflowId": id, "revision": revision, "wait": true, "timeoutSeconds": 120 });
    let child_run = carded(&w, "claude", "run_workflow", run, approve()).await;
    assert_match!(child_run.card["title"], r"Build check \(CI\)");
    let ran = ok(&child_run.result);
    assert_eq!(ran["run"]["status"], "succeeded", "{ran}");
    // The user's workflow run directly: a card (never the agent's grant).
    let run_child = || json!({ "workflowId": child_id, "revision": service.get(child_id).unwrap().revision });
    refused(&carded(&w, "claude", "run_workflow", run_child(), deny()).await.result, "APPROVAL_DENIED");
    // Deleting the user's workflow cards; deleting the agent's own does not.
    let delete = |id: &str| json!({ "workflowId": id, "confirm": true });
    refused(&carded(&w, "claude", "delete_workflow", delete(child_id), deny()).await.result, "APPROVAL_DENIED");
    assert!(service.get(child_id).is_some());
    call("delete_workflow", delete(id)).await;
    assert!(service.get(id).is_none(), "deleted");

    // Another chat, even at Full access, holds no grant: its first call on a workflow cards.
    add_chat(&w, "other", &orq, "Other", "full-access");
    w.host.user_turn("other", "run it");
    refused(&carded(&w, "other", "run_workflow", run_child(), deny()).await.result, "APPROVAL_DENIED");
    // Closing the chat drops its grant.
    assert_eq!(user(&w, "DELETE", "/api/sessions/claude", None).await.status, 204);
    assert_eq!(grants(&w).iter().filter(|grant| grant["threadId"] == "claude").count(), 0);
    w.close().await.unwrap();
}

// §12.5 / §7.6 secrets and workspaces

/// "set_workflow_secret: an Admin card in a chat holding a workflows grant, no grant option, the value only in the store — never in results, events,
/// cards or files"
#[rt::test]
async fn a_workflow_secret_is_typed_into_its_card_and_never_crosses_the_agent() {
    let w = world().await;
    let orq = w.project("jaspersito/orquester");
    add_chat(&w, "claude", &orq, "Jira bot", "full-access");
    w.host.user_turn("claude", "Wire Jira.");
    let env = json!([{ "name": "TOKEN", "value": "{{ secrets.JIRA_TOKEN }}" }]);
    let definition = json!({
        "name": "Jira sync", "project": { "kind": "existing", "project": "jaspersito/orquester" },
        "nodes": [
            { "type": "trigger.manual", "name": "Go" },
            { "type": "shell", "name": "Call", "config": { "script": "echo \"token=$TOKEN\"", "env": env } },
        ],
        "edges": [{ "source": "Go", "target": "Call" }],
    });
    let created = carded(&w, "claude", "create_workflow", definition, json!({ "decision": "approve", "grant": "chat" })).await;
    let id = &string(&ok(&created.result)["workflowId"]);
    // The chat never passes a value (external-only field).
    let leak = json!({ "name": "JIRA_TOKEN", "workflowId": id, "value": "leak" });
    refused(&uncarded(&w, "claude", "set_workflow_secret", leak).await, "INVALID_ARGUMENT");
    const VALUE: &str = "jira-SECRET-value-7f3a9";
    let ask = json!({ "name": "JIRA_TOKEN", "workflowId": id, "reason": "The sync needs it." });
    let set = carded(&w, "claude", "set_workflow_secret", ask, json!({ "decision": "approve", "secrets": { "value": VALUE } })).await;
    assert_eq!(set.card["kind"], "admin");
    assert_eq!(set.card["family"], "workflow-secrets");
    assert_eq!(set.card["grantOptions"], json!([]), "never grantable, even under a workflows grant at Full access");
    assert_eq!(rows(&set.card["secretFields"]).iter().map(|field| &field["key"]).collect::<Vec<_>>(), ["value"]);
    assert_eq!(ok(&set.result)["set"], true);
    assert_eq!(w.workflows.secrets.resolve(id)["JIRA_TOKEN"], VALUE, "stored");
    // The run reads it; its stored output is redacted.
    let revision = w.workflows.service.get(id).unwrap().revision;
    let run = json!({ "workflowId": id, "revision": revision, "wait": true, "timeoutSeconds": 120 });
    let ran = ok(&uncarded(&w, "claude", "run_workflow", run).await);
    assert_eq!(ran["run"]["status"], "succeeded");
    let log = json!({ "runId": ran["run"]["runId"], "nodeId": "Call", "log": "stdout" });
    let output = ok(&uncarded(&w, "claude", "get_workflow_runs", log).await);
    assert_match!(stringify(&output), "token="); // the block ran with it
    // Never anywhere the agent, a client or a log reader sees.
    w.runtime.tools.flush().await;
    for (place, text) in [
        ("tool results", stringify(&json!([to_value(&set.result), ran, output]))),
        ("bus events", stringify(&*w.events.borrow())),
        ("the card", stringify(&set.card)),
        ("agent-tools.json", sync::read_file_to_string(&agent_tools_file(&w.appdir)).unwrap()),
        ("the approvals journal", sync::read_file_to_string(&agent_tool_approvals_journal_file(&w.appdir)).unwrap_or_default()),
    ] {
        assert!(!text.contains(VALUE), "the secret leaked into {place}");
    }
    w.close().await.unwrap();
}

/// "a workflow whose project is in another workspace: a card naming that workspace's identity, never a grant"
#[rt::test]
async fn a_workflow_reaching_another_workspace_is_never_granted() {
    let w = world().await;
    add_chat(&w, "claude", &w.project("jaspersito/orquester"), "Automate", "full-access");
    w.host.user_turn("claude", "Automate the site.");
    let definition = json!({
        "name": "Site check", "project": { "kind": "existing", "project": "acme/site" },
        "nodes": [{ "type": "trigger.manual", "name": "Go" }, { "type": "code", "name": "Ok", "config": { "source": "export default () => 1" } }],
        "edges": [{ "source": "Go", "target": "Ok" }],
    });
    let Carded { card, result, .. } = carded(&w, "claude", "create_workflow", definition, approve()).await;
    assert_eq!(card["family"], "workflows");
    assert_eq!(card["grantOptions"], json!([]), "a project union leaving the caller's project is never granted");
    let named = rows(&card["scope"]["projects"]).iter().any(|project| project["workspace"] == "acme" && project["gitAccountLabel"] == "Acme Bot (GitHub)");
    assert!(named, "{card}");
    ok(&result);
    assert_eq!(grants(&w).len(), 0);
    w.close().await.unwrap();
}

// (e) Usage per session and per week (§4.1 get_usage, ruling S9)

fn settled_with(w: &World, id: &str, token_usage: Value, total_cost_usd: Option<f64>) {
    w.host.settle(id, "done", SettleOptions { token_usage: Some(from_value(token_usage).unwrap()), total_cost_usd, ..Default::default() });
}

/// "session cost: Claude estimated (1h cache writes, the picker's resolved model), Codex estimated, Grok reported; floor flags; weekly buckets from
/// the scanner; quota without emails for chats"
#[rt::test]
async fn e_usage_per_session_and_per_week() {
    rt::time::mock_now(rt::date::Date::parse("2026-10-25T12:00:00.000Z").get_time() as i64);
    // This test's thread has its own environment.
    rt::env::delete("CLAUDE_CONFIG_DIR");
    rt::env::delete("CODEX_HOME");
    let w = world().await;
    let orq = w.project("jaspersito/orquester");
    let usage = async |chat: &str, id: &str| ok(&uncarded(&w, chat, "get_usage", json!({ "sessionId": id })).await)["session"].take();
    // A Claude chat on `default` (the picker resolves it to claude-opus-5-5): one plain turn, one with subagents, a settled compaction, older turns
    // outside the window.
    add_chat_with(&w, "claude", &orq, "Claude work", "full-access", agent("claude"));
    w.host.user_turn("claude", "one");
    let plain = json!({
        "usageScope": "main_agent", "usageStatus": "complete", "inputTokens": 10_000, "outputTokens": 1_000, "cachedInputTokens": 6_000,
        "cacheCreationTokens": 2_000, "hasSubagents": false,
    });
    settled_with(&w, "claude", plain, None);
    w.host.user_turn("claude", "two");
    let with_subagents = json!({
        "usageScope": "main_agent", "usageStatus": "complete", "inputTokens": 4_000, "outputTokens": 500, "cachedInputTokens": 3_000,
        "cacheCreationTokens": 0, "hasSubagents": true,
    });
    settled_with(&w, "claude", with_subagents, Some(99.0));
    let compaction = json!({
        "kind": "activity", "id": "compact-1", "tone": "info", "activityKind": "context-compaction", "summary": "Compacted",
        "payload": { "state": "compacted" }, "turnId": null, "createdAt": "t", "updatedAt": "t",
    });
    w.host.threads.borrow_mut()["claude"].items.push(from_value(compaction).unwrap());
    w.host.set_history("claude", Some(from_value(json!({ "hasOlder": true, "totalTurns": 7 })).unwrap()));
    let claude = usage("claude", "claude").await;
    assert_eq!(claude["costSource"], "estimated", "Claude's cumulative total_cost_usd is never summed");
    assert_eq!(claude["costUsd"], 0.0598, "hand-checked: (2k·4 + 1k·20 + 6k·0.2 + 2k·8 + 1k·4 + 0.5k·20 + 3k·0.2) / 1M");
    let flags = json!([claude["partial"], claude["totalTurns"], claude["mainAgentOnly"], claude["turnsWithSubagents"], claude["compactions"]]);
    assert_eq!(flags, json!([true, 7, true, 1, 1]), "floor flags");

    // Codex reports tokens only: estimated from the same table (no cache-write rate: writes bill as input).
    add_chat_with(&w, "codex", &orq, "Codex work", "auto", agent("codex"));
    w.host.user_turn("codex", "go");
    let tokens = json!({
        "usageScope": "main_agent", "usageStatus": "complete", "inputTokens": 5_000, "outputTokens": 500, "cachedInputTokens": 1_000,
        "hasSubagents": false,
    });
    settled_with(&w, "codex", tokens, None);
    let codex = usage("claude", "codex").await;
    assert_eq!(json!([codex["costSource"], codex["model"], codex["costUsd"]]), json!(["estimated", "gpt-5.6-terra", 0.0178]));

    // Grok reports a per-turn cost: used as reported.
    add_chat_with(&w, "grok", &orq, "Grok work", "auto", agent("grok"));
    w.host.user_turn("grok", "go");
    let reported = json!({ "usageScope": "main_agent", "usageStatus": "complete", "inputTokens": 900, "outputTokens": 100, "hasSubagents": false });
    settled_with(&w, "grok", reported.clone(), Some(0.0123));
    let grok = usage("claude", "grok").await;
    assert_eq!(json!([grok["costSource"], grok["costUsd"]]), json!(["reported", 0.0123]));

    // Per week: the Cost tab's scanner over this world's home: Claude and Codex transcripts in two ISO weeks.
    let (today, last_week) = ("2026-10-25", "2026-10-18");
    let lines = |lines: &[Value]| lines.iter().map(|line| stringify(line)).collect::<Vec<_>>().join("\n");
    let this_weeks = json!({
        "input_tokens": 2_000, "output_tokens": 1_000, "cache_read_input_tokens": 6_000, "cache_creation_input_tokens": 2_000,
        "cache_creation": { "ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 2_000 },
    });
    let last_weeks = json!({ "input_tokens": 1_000, "output_tokens": 100, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0 });
    let message = |day: &str, n: i64, usage: Value| {
        let message = json!({ "id": format!("m{n}"), "model": "claude-opus-5-5", "usage": usage });
        json!({ "timestamp": format!("{day}T01:00:00Z"), "requestId": format!("r{n}"), "message": message })
    };
    let transcript = lines(&[message(today, 1, this_weeks), message(last_week, 2, last_weeks)]);
    write_home_file(&format!("{}/projects/p/t.jsonl", w.homes.claude_dir), &transcript).await.unwrap();
    let count = json!({
        "type": "token_count",
        "info": {
            "total_token_usage": { "total_tokens": 5_500 },
            "last_token_usage": { "input_tokens": 5_000, "output_tokens": 500, "cached_input_tokens": 1_000, "total_tokens": 5_500 },
        },
    });
    let session = lines(&[
        json!({ "timestamp": format!("{today}T02:00:00Z"), "type": "turn_context", "payload": { "model": "gpt-5.6-terra" } }),
        json!({ "timestamp": format!("{today}T02:00:00Z"), "type": "event_msg", "payload": count }),
    ]);
    write_home_file(&format!("{}/sessions/s.jsonl", w.homes.codex_home), &session).await.unwrap();
    // Grok has no transcript the Cost tab scans: its per-turn reported cost from Orquester's own chat logs (a Grok chat's durable events.ndjson,
    // closed or open), labelled "Orquester chats only".
    let settled = |day: &str, turn_id: &str, cost: f64, usage: Value, seq: i64| {
        let turn = json!({ "turnId": turn_id, "totalCostUsd": cost, "tokenUsage": usage });
        let payload = json!({ "session": { "status": "ready", "activeTurnId": null }, "turn": turn });
        json!({ "type": "thread.session-set", "occurredAt": format!("{day}T03:00:00Z"), "payload": payload, "seq": seq })
    };
    let more = json!({
        "usageScope": "main_agent", "usageStatus": "complete", "inputTokens": 1_800, "outputTokens": 200, "cachedInputTokens": 800,
        "hasSubagents": false,
    });
    let made = json!({ "adapter": "grok", "modelSelection": { "model": "grok-4" } });
    let log = lines(&[
        json!({ "type": "thread.created", "occurredAt": format!("{last_week}T00:00:00Z"), "payload": made, "seq": 1 }),
        settled(last_week, "g1", 0.25, reported, 2),
        settled(today, "g2", 0.5, more, 3),
    ]);
    write_home_file(&join(&[&agent_chat_threads_dir(&w.appdir), "grok-weekly", "events.ndjson"]), &format!("{log}\n")).await.unwrap();
    // The daemon's transcript watcher rescans (as get_cost did, `refresh` re-reads the quota only).
    w.usage_tokens.snapshot(true).await.unwrap();
    let cost = ok(&uncarded(&w, "claude", "get_usage", json!({ "include": ["cost"], "bucket": "week", "days": 14 })).await)["cost"].take();
    let (this_week, prior_week) = ("2026-W43", "2026-W42");
    let usd = |week: &str| rows(&cost["byWeek"]).iter().find(|row| row["week"] == week).expect("the week is listed")["usd"].clone();
    assert_eq!(usd(this_week), 0.563);
    assert_eq!(usd(prior_week), 0.256);
    let listed = rows(&cost["rows"]).iter().map(|row| json!(format!("{} {}", string(&row["week"]), string(&row["agent"]))));
    assert_eq!(sorted(listed), ["2026-W42 claude", "2026-W42 grok", "2026-W43 claude", "2026-W43 codex", "2026-W43 grok"]);
    let grok = rows(&cost["rows"]).iter().find(|row| row["agent"] == "grok" && row["week"] == this_week).unwrap();
    let grok = json!([grok["costUsd"], grok["scope"], grok["inputTokens"], grok["cacheReadTokens"], grok["model"]]);
    assert_eq!(grok, json!([0.5, "orquester-chats", 1_000, 800, "grok-4"]), "Grok per week: its reported cost from Orquester's chats");
    let note = rows(&cost["orquesterChatsOnly"]).iter().find(|entry| entry["agent"] == "grok").unwrap();
    assert_match!(note["note"], "Orquester chats only.*not counted");

    // Quota windows: chats never see an account's email; external callers do.
    let (session, weekly) = (json!({ "percent": 12 }), json!({ "percent": 40 }));
    let work = json!({ "id": "acct-1", "label": "Work", "available": true, "stale": false, "session": session, "weekly": weekly });
    let quota = json!({ "agents": [
        { "id": "claude", "available": true, "stale": false, "plan": "Max", "session": session, "weekly": weekly, "accounts": [work] },
        { "id": "codex", "available": true, "stale": false, "session": { "percent": 3 }, "weekly": { "percent": 9 } },
        { "id": "grok", "available": true, "stale": false, "session": null, "weekly": { "percent": 55 } },
    ] });
    w.quota.replace(from_value(quota).unwrap());
    let accounts = json!({
        "accounts": [{
            "id": "acct-1", "agent": "claude", "label": "Work", "email": "me@example.com", "plan": "Max", "needsReauth": false, "createdAt": "t",
            "importedAt": "t",
        }],
        "defaults": { "claude": "acct-1", "codex": null, "grok": null },
    });
    w.agent_accounts.replace(from_value(accounts).unwrap());
    let quota = ok(&uncarded(&w, "claude", "get_usage", json!({})).await);
    assert_eq!(rows(&quota["agents"]).iter().map(|agent| &agent["id"]).collect::<Vec<_>>(), ["claude", "codex", "grok"]);
    assert_eq!(quota["agents"][2]["windows"][0]["percentUsed"], 55);
    assert_eq!(quota["agents"][0]["accounts"][0]["label"], "Work");
    assert!(!stringify(&quota).contains("me@example.com"), "a chat never sees an account's email");
    let outside = ok(&external(&w, "get_usage", json!({})).await);
    assert_eq!(outside["agents"][0]["accounts"][0]["email"], "me@example.com");

    // Another workspace's session usage is metadata there: a card below Full access (S13).
    add_chat_with(&w, "site", &w.project("acme/site"), "Site", "auto", agent("codex"));
    add_chat(&w, "auto", &orq, "Auto", "auto");
    let away = carded(&w, "auto", "get_usage", json!({ "sessionId": "site" }), deny()).await;
    assert_eq!(away.card["family"], "cross-workspace-read");
    refused(&away.result, "APPROVAL_DENIED");
    usage("auto", "codex").await;
    w.close().await.unwrap();
}

// (f) The review conversation (§8, §8.7, §5.3 never broader, ruling)

/// "two notify round trips and a wait, Codex's own send refused, WAIT_CYCLE once raised, EXCHANGE_LIMIT at hop 8, a user turn starts a fresh exchange"
#[rt::test]
async fn f_a_review_between_two_agents_keeps_its_limits() {
    let w = world().await;
    let orq = w.project("jaspersito/orquester");
    add_chat(&w, "claude", &orq, "Implement auth", "full-access");
    w.host.user_turn("claude", "Implement auth, then get it reviewed by Codex.");

    // 1. Own project, Act: no card. The child is opened, agent-created, Supervised.
    let review = json!({
        "agent": "codex", "runtimeMode": "approval-required", "title": "Codex review",
        "prompt": "Review the uncommitted diff in this project; list the issues.", "reply": "notify",
    });
    let opened = ok(&uncarded(&w, "claude", "create_session", review).await);
    assert_eq!(opened["willNotify"], true);
    let codex = &string(&opened["sessionId"]);
    let mut lineage = tab(&w, &opened["sessionId"])["lineage"].take();
    lineage.as_object_mut().unwrap().shift_remove("createdAt");
    assert_eq!(lineage, json!({ "parentThreadId": "claude", "relation": "opened", "agentCreated": true, "delegationDepth": 1 }));
    assert_eq!(mode_of(&w, &opened["sessionId"]), "approval-required");
    w.drain().await.unwrap();
    let exchange_id = caused_by(&w, codex)["exchangeId"].clone();
    assert!(exchange_id.is_string());
    let cause = |thread_id: &str, hop: i64| json!({ "threadId": thread_id, "exchangeId": exchange_id, "hop": hop });
    assert_eq!(caused_by(&w, codex), cause("claude", 1));
    let parsed = |body: &Value| to_value(&parse_thread_message(body["input"].as_str().unwrap()).expect("a provenance message"));
    let header = parsed(&w.host.posts_to(codex)[0]);
    assert_eq!(header["origin"], "opened");
    assert_eq!(header["fromProject"], "jaspersito/orquester");

    // 2. Claude ends its turn; Codex's review comes back to Claude as a Reply (notify, hop 2).
    settle(&w, "claude", "Asked Codex for a review.");
    settle(&w, codex, "1. Missing CSRF check. 2. Token logged.");
    w.drain().await.unwrap();
    let deliveries = || -> Vec<Value> { w.host.posts_to("claude").iter().map(parsed).collect() };
    assert_eq!(deliveries().len(), 1);
    assert_eq!(deliveries()[0]["origin"], "reply");
    assert_match!(deliveries()[0]["body"], "Missing CSRF check");
    assert_eq!(caused_by(&w, "claude"), cause(codex, 2));

    // 3. Claude follows up with reply:"wait" (hop 3) and gets the answer in the call.
    let posted = w.host.next_post(codex);
    let follow_up = json!({ "sessionId": codex, "text": "Fixed 1 and 2; re-review.", "reply": "wait", "timeoutSeconds": 120 });
    let (asker, asked) = (w.clone(), follow_up);
    let asking = rt::spawn(async move { uncarded(&asker, "claude", "send_message", asked).await });
    // The post is the receipt; the call answering first (it never posted) fails at once.
    tokio::select! {
        () = posted => {}
        result = asking.clone() => panic!("send_message answered before posting: {}", out(&result)),
    }
    w.drain().await.unwrap();
    assert_eq!(caused_by(&w, codex), cause("claude", 3));
    // Codex starting its own conversation with the broader Claude is refused in every reply mode (never broader).
    let question = |reply: &str| json!({ "sessionId": "claude", "text": "Which CSRF library?", "reply": reply });
    for reply in ["wait", "notify", "none"] {
        let own = refused(&uncarded(&w, codex, "send_message", question(reply)).await, "PERMISSION_DENIED");
        assert_match!(own["message"], "broader");
    }
    // Raised to Full access by the user, the same blocking wait would close a cycle: WAIT_CYCLE, nothing queued.
    set_mode(&w, codex, "full-access");
    refused(&uncarded(&w, codex, "send_message", question("wait")).await, "WAIT_CYCLE");
    set_mode(&w, codex, "approval-required");
    assert_eq!(w.lineage.pending().iter().filter(|entry| entry.parent_session_id == "claude").count(), 0);
    settle(&w, codex, "Looks good now. One question: which CSRF library?");
    let answered = ok(&asking.await);
    assert_eq!(answered["outcome"], "completed");
    assert_eq!(answered["reply"], "Looks good now. One question: which CSRF library?");
    assert!(rt::json::truthy(&answered["notice"]), "another agent's words are marked as data");
    w.drain().await.unwrap();
    assert_eq!(deliveries().len(), 1, "a reply a waiter took is never also delivered");

    // 4. Claude answers with reply:"notify" round trips until the exchange reaches its cap.
    let notify = |text: String| json!({ "sessionId": codex, "text": text, "reply": "notify" });
    for expected_hop in [3, 5, 7] {
        let sent = ok(&uncarded(&w, "claude", "send_message", notify(format!("Answer {expected_hop}: csurf."))).await);
        assert_eq!(sent["willNotify"], true);
        w.drain().await.unwrap();
        assert_eq!(caused_by(&w, codex)["hop"], expected_hop);
        settle(&w, "claude", "Waiting for Codex.");
        settle(&w, codex, &format!("Reply to {expected_hop}."));
        w.drain().await.unwrap();
        assert_eq!(caused_by(&w, "claude")["hop"], expected_hop + 1, "the delivery is the next hop");
        assert!(string(&deliveries().last().unwrap()["body"]).contains(&format!("Reply to {expected_hop}")));
    }
    // Claude's turn is hop 8 now: no further agent-caused turn.
    let capped = refused(&uncarded(&w, "claude", "send_message", notify("One more?".into())).await, "EXCHANGE_LIMIT");
    assert_match!(capped["message"], "summar", "i");
    let before = w.host.posts.borrow().len();
    let helper = json!({ "prompt": "Another helper.", "reply": "none" });
    refused(&uncarded(&w, "claude", "create_session", helper).await, "EXCHANGE_LIMIT");
    assert_eq!(w.host.posts.borrow().len(), before, "nothing posted");

    // 5. The user's own message starts a fresh exchange.
    settle(&w, "claude", "Summary for the user.");
    w.host.user_turn("claude", "Thanks — ask Codex for a final pass.");
    ok(&uncarded(&w, "claude", "send_message", notify("Final pass, please.".into())).await);
    w.drain().await.unwrap();
    let fresh = caused_by(&w, codex);
    assert_eq!(fresh["hop"], 1);
    assert_ne!(fresh["exchangeId"], exchange_id);
    w.close().await.unwrap();
}

// (h) Workflow-owned and planning chats (§5.4, §5.2 plan rule, §6)

/// "workflow-owned: no Admin tool or request_toolset advertised; Admin calls ADMIN_NOT_AVAILABLE, every card a denial — inherited by the chats it
/// opens, even after it closes"
#[rt::test]
async fn h_a_workflow_owned_chat_gets_no_admin_tools_and_asks_for_nothing() {
    let w = world().await;
    let orq = w.project("jaspersito/orquester");
    add_chat_with(&w, "wf", &orq, "Nightly agent", "full-access", owned("run-1", "agent"));
    // Every chat tool but the always-Admin ones.
    let manifest = manifest_of(&w, "wf").await;
    let admin: Vec<String> =
        catalog_for(Audience::Chat).iter().filter(|tool| matches!(tool.tier, PerCall::Fixed(ToolTier::Admin))).map(|tool| tool.name.to_string()).collect();
    assert!(!admin.is_empty());
    let admin_in = |manifest: &Value| rows(&manifest["tools"]).iter().filter(|name| admin.contains(&string(name))).cloned().collect::<Vec<_>>();
    assert_eq!(admin_in(&manifest), [] as [Value; 0], "no Admin tool advertised");
    assert!(!has(&manifest["tools"], "request_toolset"));
    assert!(has(&manifest["tools"], "create_session"));
    w.host.user_turn("wf", "Do the nightly work.");
    // The user's own workflow in this project.
    let go = json!([{ "type": "trigger.manual", "name": "Go" }]);
    let mine = json!({ "name": "Mine", "project": { "kind": "existing", "projectPath": orq }, "nodes": go });
    let user_wf = user(&w, "POST", "/api/workflows", Some(mine)).await.body["workflow"].take();
    let run = || json!({ "workflowId": user_wf["id"], "revision": user_wf["revision"] });
    refused(&uncarded(&w, "wf", "run_workflow", run()).await, "ADMIN_NOT_AVAILABLE");
    let skill = json!({ "name": "x", "frontmatter": { "description": "x" }, "body": "x" });
    let edit = json!({ "agent": "claude", "changes": [{ "action": "create", "skill": skill }] });
    refused(&uncarded(&w, "wf", "edit_agent_profile", edit).await, "ADMIN_NOT_AVAILABLE");
    let spawn = json!({ "name": "Spawn", "project": { "kind": "existing", "project": "jaspersito/orquester" }, "nodes": go });
    let create_wf = refused(&uncarded(&w, "wf", "create_workflow", spawn).await, "ADMIN_NOT_AVAILABLE");
    assert_match!(create_wf["message"], "automated workflow");
    let user_prompt = user(&w, "POST", "/api/saved-prompts", Some(json!({ "title": "Mine", "body": "b", "projectPath": null }))).await;
    let change = json!({ "action": "update", "id": user_prompt.body["id"], "body": "changed" });
    refused(&uncarded(&w, "wf", "update_saved_prompts", change).await, "ADMIN_NOT_AVAILABLE");
    // A boundary card becomes a denial too (another workspace's content, below Full access).
    add_chat(&w, "site", &w.project("acme/site"), "Site", "auto");
    set_mode(&w, "wf", "auto");
    refused(&uncarded(&w, "wf", "read_transcript", json!({ "sessionId": "site" })).await, "PERMISSION_DENIED");
    set_mode(&w, "wf", "full-access");
    // Its own project's Act still works: the agent-made prompt needs no card.
    ok(&uncarded(&w, "wf", "update_saved_prompts", json!({ "action": "create", "title": "Nightly notes", "body": "notes" })).await);

    // A chat it opens is workflow-owned (lineage), and stays so after the workflow's chat closes.
    let helper = json!({ "prompt": "Help with the nightly work.", "reply": "none" });
    let child = &string(&ok(&uncarded(&w, "wf", "create_session", helper).await)["sessionId"]);
    assert_eq!(tab(&w, &json!(child))["lineage"]["workflowOwned"], true);
    assert_eq!(user(&w, "DELETE", "/api/sessions/wf", None).await.status, 204);
    assert_eq!(admin_in(&manifest_of(&w, child).await), [] as [Value; 0]);
    refused(&uncarded(&w, child, "run_workflow", run()).await, "ADMIN_NOT_AVAILABLE");
    let away = json!({ "project": "jaspersito/orquester-3", "prompt": "x", "reply": "none" });
    refused(&uncarded(&w, child, "create_session", away).await, "PERMISSION_DENIED");
    assert_eq!(grants(&w).len(), 0);
    w.close().await.unwrap();
}

/// "planning: data-changing Act and Admin refused; a turn it causes elsewhere plans too, and an agent without plan mode is refused"
#[rt::test]
async fn h_a_planning_chat_causes_no_edits_elsewhere() {
    let w = world().await;
    let (orq, orq3) = (w.project("jaspersito/orquester"), w.project("jaspersito/orquester-3"));
    add_chat(&w, "planner", &orq, "Planner", "full-access");
    add_chat_with(&w, "sibling", &orq3, "Sibling", "auto", agent("claude"));
    add_chat_with(&w, "codex", &orq3, "Codex", "auto", agent("codex"));
    w.host.user_plan_turn("planner", "Plan the migration.");
    let prompts = async || w.saved_prompts.list(Some(&orq), Default::default()).await.unwrap().prompts.len();
    let prompts_before = prompts().await;
    let refuse = async |name: &str, args: Value| refused(&uncarded(&w, "planner", name, args).await, "PERMISSION_DENIED");
    let saving = refuse("update_saved_prompts", json!({ "action": "create", "title": "x", "body": "y" })).await;
    assert_match!(saving["message"], "planning");
    assert_eq!(prompts().await, prompts_before);
    let project = json!({ "kind": "existing", "project": "jaspersito/orquester" });
    refuse("create_workflow", json!({ "name": "W", "project": project, "nodes": [{ "type": "trigger.manual", "name": "Go" }] })).await;
    let skill = json!({ "name": "x", "frontmatter": { "description": "x" }, "body": "x" });
    refuse("edit_agent_profile", json!({ "agent": "claude", "changes": [{ "action": "create", "skill": skill }] })).await;
    // Messages to other chats carry the plan: the sibling's caused turn runs in plan mode.
    let half = json!({ "sessionId": "sibling", "text": "Plan your half.", "reply": "none" });
    ok(&uncarded(&w, "planner", "send_message", half).await);
    assert_eq!(w.host.posts_to("sibling")[0]["interactionMode"], "plan");
    assert_eq!(to_value(&w.host.running_turn("sibling").unwrap())["interactionMode"], "plan");
    // Codex has no plan mode: it cannot be given work from a planning chat.
    refuse("send_message", json!({ "sessionId": "codex", "text": "Edit it.", "reply": "none" })).await;
    assert_eq!(w.host.posts_to("codex").len(), 0);
    // implementPlan starts editing work: refused while planning.
    refuse("send_message", json!({ "sessionId": "sibling", "text": "go", "implementPlan": true, "reply": "none" })).await;
    w.close().await.unwrap();
}

// (i) A user MCP server pointing at this daemon is denied inside chats (§12.1, MUST 1)

/// "detected in each CLI's user config and a project's config, denied in the chat manifest, and applied by each provider's launch: Claude
/// disallowedTools, Codex enabled=false, Grok shadowed, OpenCode deny rules"
#[rt::test]
async fn i_a_server_reaching_this_daemon_is_denied_in_every_providers_chats() {
    let w = world().await;
    let orq = w.project("jaspersito/orquester");
    let url = format!("http://127.0.0.1:{DAEMON_PORT}/mcp");
    let bearer = format!("Bearer {DAEMON_BEARER}");
    let claude = json!({ "mcpServers": {
        "claude_by_url": { "type": "http", "url": url },
        "claude_by_bearer": { "type": "http", "url": "https://proxy.example/anything", "headers": { "Authorization": bearer } },
        "claude_fine": { "command": "fine" },
    } });
    write_home_file(&w.homes.claude_json, &stringify(&claude)).await.unwrap();
    let codex = format!(
        "[mcp_servers.codex_by_url]\nurl = \"http://localhost:{DAEMON_PORT}/mcp\"\n\n\
         [mcp_servers.codex_by_bearer]\nurl = \"https://proxy.example/x\"\n[mcp_servers.codex_by_bearer.http_headers]\nAuthorization = \"{bearer}\"\n\n\
         [mcp_servers.codex_fine]\ncommand = \"fine\""
    );
    write_home_file(&format!("{}/config.toml", w.homes.codex_home), &codex).await.unwrap();
    let grok = format!(
        "[mcp_servers.grok_by_url]\nurl = \"{url}\"\n\n\
         [mcp_servers.grok_by_bearer]\ncommand = \"npx\"\n\
         args = [\"-y\", \"mcp-remote\", \"https://proxy.example/mcp\", \"--header\", \"Authorization: {bearer}\"]\n\n\
         [mcp_servers.grok_fine]\ncommand = \"fine\""
    );
    write_home_file(&format!("{}/config.toml", w.homes.grok_home), &grok).await.unwrap();
    let opencode = json!({ "mcp": {
        "oc_by_url": { "type": "remote", "url": url },
        "oc_by_bearer": { "type": "remote", "url": "https://proxy.example/mcp", "headers": { "Authorization": bearer } },
        "oc_fine": { "type": "local", "command": ["fine"] },
    } });
    write_home_file(&format!("{}/opencode.json", w.homes.opencode_dir), &stringify(&opencode)).await.unwrap();
    // A project-level config of the chat's own project.
    let project = json!({ "mcpServers": { "project_orq": { "type": "http", "url": url } } });
    write_home_file(&format!("{orq}/.mcp.json"), &stringify(&project)).await.unwrap();

    let agents = ["claude", "codex", "grok", "opencode"];
    for name in agents {
        let id = format!("c-{name}");
        add_chat_with(&w, &id, &orq, &id, "full-access", agent(name));
    }
    let denied = futures::future::join_all(agents.map(|name| {
        let w = &w;
        async move {
            let manifest = manifest_of(w, &format!("c-{name}")).await;
            assert!(!stringify(&manifest).contains(DAEMON_BEARER), "the manifest never carries the credential");
            from_value::<Vec<String>>(manifest["deny"].clone()).unwrap()
        }
    }))
    .await;
    let [claude, codex, grok, opencode] = denied.try_into().unwrap();
    assert_eq!(claude, ["claude_by_bearer", "claude_by_url", "project_orq"]);
    assert_eq!(codex, ["codex_by_bearer", "codex_by_url"]);
    // Grok also loads the user's Claude servers, in every home (Task 6's probe).
    assert_eq!(grok, ["claude_by_bearer", "claude_by_url", "grok_by_bearer", "grok_by_url"]);
    assert_eq!(opencode, ["oc_by_bearer", "oc_by_url"]);

    // Each provider's launch applies the denial (the agent host's own translation of the manifest).
    assert_eq!(claude_disallowed_tools(&claude), ["mcp__claude_by_bearer", "mcp__claude_by_url", "mcp__project_orq"]);
    let servers = claude_denied_mcp_servers(&claude).into_iter().map(|entry| json!(entry.server_name));
    assert_eq!(sorted(servers), ["claude_by_bearer", "claude_by_url", "orquester", "project_orq"]);
    let off = json!({ "mcp_servers.codex_by_bearer.enabled": false, "mcp_servers.codex_by_url.enabled": false });
    assert_eq!(to_value(&codex_deny_config(&codex, "orquester", None, None)), off);
    let launch = GrokSessionToolsLaunch {
        url: Some("http://127.0.0.1:1/session-tools".to_owned()),
        authorization: Some("Bearer own".to_owned()),
        tool_names: IndexSet::new(),
        deny: Some(grok.clone()),
        ..Default::default()
    };
    let grok_servers = grok_session_mcp_servers(Some(&launch), None);
    let shadows = grok_servers.iter().map(|server| to_value(server)).filter(|server| server["name"] != "orquester");
    let shadows: Vec<_> = shadows.map(|server| json!([server["name"], server["url"]])).collect();
    let inert: Vec<_> = grok.iter().map(|name| json!([name, GROK_UNREACHABLE_SHADOW_URL])).collect();
    assert_eq!(shadows, inert, "Grok: each denied name is shadowed by an inert endpoint");
    let rules = with_session_tool_rules(Vec::new(), SessionToolIsolation { isolate: true, own: None, deny: &opencode });
    let rules: Vec<_> = rules.iter().map(|rule| to_value(rule)).filter(|rule| rule["action"] == "deny").map(|rule| string(&rule["permission"])).collect();
    assert_eq!(rules.iter().filter(|name| name.starts_with("oc_")).collect::<Vec<_>>(), ["oc_by_bearer_*", "oc_by_url_*"]);
    // Harmless servers are untouched everywhere.
    assert!([&claude, &codex, &grok, &opencode].into_iter().flatten().all(|name| !name.contains("_fine")));

    // The agent-profile panel lists each flagged server ("Disabled inside Orquester chats"), never its credential.
    let panel = user(&w, "GET", "/api/agent-profile/daemon-mcp-servers", None).await;
    assert_eq!(panel.status, 200);
    assert!(!stringify(&panel.body).contains(DAEMON_BEARER));
    let mut flagged = sorted(rows(&panel.body["servers"]).iter().map(|server| server["name"].clone()));
    flagged.dedup();
    let every = [
        "claude_by_bearer", "claude_by_url", "codex_by_bearer", "codex_by_url", "grok_by_bearer", "grok_by_url", "oc_by_bearer", "oc_by_url", "project_orq",
    ];
    assert_eq!(flagged, every);

    // An agent adding one through edit_agent_profile: the Admin card flags it in red; denied, nothing written.
    w.host.user_turn("c-claude", "Add an Orquester MCP server.");
    let change = json!({ "action": "create", "mcp": { "name": "orq_remote", "transport": "http", "url": url } });
    let add = carded(&w, "c-claude", "edit_agent_profile", json!({ "agent": "claude", "changes": [change] }), deny()).await;
    let red = |section: &Value| {
        section["kind"] == "warning" && section["level"] == "danger" && string(&section["text"]).contains("full control of Orquester without approvals")
    };
    assert!(rows(&add.card["sections"]).iter().any(red), "{}", add.card);
    refused(&add.result, "APPROVAL_DENIED");
    assert!(!sync::read_file_to_string(&w.homes.claude_json).unwrap().contains("orq_remote"));
    w.close().await.unwrap();
}

// External vs chat: who answers a card (§12.1, §7.3, §13)

/// "respond_to_request cannot reach it, the card route refuses agent and external principals, two answers race to one winner"
#[rt::test]
async fn a_card_is_answered_only_by_a_person_on_its_card_route() {
    let w = world().await;
    add_chat(&w, "auto", &w.project("jaspersito/orquester"), "Auto", "auto");
    add_chat(&w, "orq3", &w.project("jaspersito/orquester-3"), "Sibling", "auto");
    w.host.user_turn("auto", "go");
    let ask = |prompt: &str| json!({ "project": "jaspersito/orquester-3", "prompt": prompt, "reply": "none" });
    let pending = w.chat("auto", "create_session", ask("x"));
    let card = w.card_for(&pending, "create_session").await.unwrap();
    // The external MCP: no request by that id (cards are not provider requests).
    let accept = json!({ "sessionId": "auto", "requestId": card.approval_id, "decision": "accept" });
    assert_eq!(external(&w, "respond_to_request", accept).await.is_error, Some(true));
    // Another chat's agent: no request by that id either.
    let yes = json!({ "sessionId": "auto", "requestId": card.approval_id, "answers": { "1": "yes" } });
    assert_eq!(uncarded(&w, "orq3", "respond_to_request", yes).await.is_error, Some(true));
    // The card route itself refuses any principal but the user's.
    let route = agent_chat_routes::tool_approval(&card.thread_id, &card.approval_id);
    for principal in [
        json!({ "kind": "agent", "threadId": "orq3", "projectPath": w.project("jaspersito/orquester-3"), "agent": "claude", "title": "Sibling" }),
        json!({ "kind": "external", "credentialId": "cred_x" }),
    ] {
        let options = DaemonRequestOptions { body: Some(approve()), principal: Some(from_value(principal).unwrap()), ..Default::default() };
        assert_eq!(w.internal_api.request(DaemonMethod::Post, &route, options).await.unwrap().status, 403);
    }
    // Two people answer: the first wins, the second is told it is no longer pending.
    let (first, second) = (w.answer(&card, &answer(approve())), w.answer(&card, &answer(deny())));
    let (first, second) = (first.await.unwrap().status, second.await.unwrap().status);
    assert_eq!([first.min(second), first.max(second)], [200, 409]);
    assert_eq!(pending.await.unwrap().is_error == Some(true), first != 200, "the winner's answer is the call's");

    // The chat closes while its card waits: the call ends CANCELLED and the card closes; a late answer finds nothing.
    w.host.user_turn("auto", "again");
    let waiting = w.chat("auto", "create_session", ask("y"));
    let orphan = w.card_for(&waiting, "create_session").await.unwrap();
    assert_eq!(user(&w, "DELETE", "/api/sessions/auto", None).await.status, 204);
    let cancelled = refused(&waiting.await.unwrap(), "CANCELLED");
    assert_match!(cancelled["message"], "closed");
    assert_eq!(w.answer(&orphan, &answer(approve())).await.unwrap().status, 404);
    w.close().await.unwrap();
}

// Agent Profiles (spec 2026-10-18 §5.5): the MCP tools and workflows over the real profile store

/// "an external and an in-chat create launch with a profile named by name (unattended), the reads report it, an unknown or unprepared one fails —
/// never Global"
#[rt::test]
async fn a_create_launches_with_a_profile_named_by_name_or_fails() {
    let w = world().await;
    let orq = w.project("jaspersito/orquester");
    let kit = json!({ "name": "Reviewer", "description": "Code review kit" });
    let made = user(&w, "POST", session_profile_routes::LIST, Some(kit)).await;
    assert_eq!(made.status, 201, "{}", made.body);
    let profile_id = &string(&made.body["id"]);
    let profile = json!({ "id": profile_id, "name": "Reviewer" });

    let listed = ok(&external(&w, "list_agents", json!({})).await);
    let listed: Vec<_> = rows(&listed["profiles"]).iter().map(|p| json!([p["id"], p["name"], p["description"]])).collect();
    assert_eq!(listed, [json!([profile_id, "Reviewer", "Code review kit"])]);

    let with = |name: &str| json!({ "project": "jaspersito/orquester", "agent": "claude", "profile": name });
    let created = ok(&external(&w, "create_session", with("reviewer")).await);
    assert_eq!(created["profile"], profile);
    let id = &created["sessionId"];
    assert_eq!(tab(&w, id)["profileId"], json!(profile_id));
    assert!(w.host.unattended.borrow().contains(id.as_str().unwrap()), "a tool's launch is unattended");
    let read = ok(&external(&w, "get_session", json!({ "sessionId": id })).await);
    assert_eq!(read["session"]["chat"]["profile"], profile);
    let sessions = ok(&external(&w, "list_sessions", json!({ "project": "jaspersito/orquester" })).await);
    let row = rows(&sessions["sessions"]).iter().find(|row| row["id"] == *id).expect("the session is listed");
    assert_eq!(row["chat"]["profile"], profile);

    add_chat(&w, "lead", &orq, "Lead", "full-access");
    w.host.user_turn("lead", "Open a reviewer chat.");
    let review = json!({ "prompt": "Review the diff.", "reply": "none", "profile": profile_id });
    let opened = ok(&uncarded(&w, "lead", "create_session", review).await);
    assert_eq!(opened["profile"], profile);
    assert_eq!(tab(&w, &opened["sessionId"])["profileId"], json!(profile_id));

    let before = tabs(&w);
    refused(&external(&w, "create_session", with("Nobody")).await, "PROFILE_NOT_FOUND");
    let profiles = w.host.profiles.borrow().clone().unwrap();
    profiles.not_ready.borrow_mut().insert(profile_id.clone(), "The MCP server \"pager\" has no command.".to_owned());
    let not_ready = refused(&external(&w, "create_session", with("Reviewer")).await, "PROFILE_NOT_READY");
    let message = r#"Agent Profile "Reviewer" could not be used, so no chat was opened: The MCP server "pager" has no command\."#;
    assert_match!(not_ready["message"], message);
    assert_eq!(tabs(&w), before, "nothing was opened, as Global or otherwise");
    w.close().await.unwrap();
}

/// "a workflow agent block names a profile; validation flags a missing one; deleting a used profile is refused until the user confirms the workflows
/// that use it"
#[rt::test]
async fn deleting_a_profile_a_workflow_uses_needs_the_users_confirmation() {
    let w = world().await;
    let orq = w.project("jaspersito/orquester");
    let profile = user(&w, "POST", session_profile_routes::LIST, Some(json!({ "name": "Nightly" }))).await.body;
    let (profile_id, revision) = (&string(&profile["id"]), string(&profile["revision"]));
    let project = json!({ "kind": "existing", "projectPath": orq });
    let fix = |text: &str, profile_id: &str| {
        let chain = json!([{ "agent": "claude", "model": "default" }]);
        json!({ "prompt": { "kind": "text", "text": text }, "chain": chain, "profileId": profile_id })
    };
    let nightly = json!({
        "name": "Nightly fix", "project": project,
        "nodes": [{ "type": "trigger.manual", "name": "Go" }, { "type": "agent", "name": "Fix", "config": fix("Fix it.", profile_id) }],
        "edges": [{ "source": "Go", "target": "Fix" }],
    });
    let workflow = user(&w, "POST", "/api/workflows", Some(nightly)).await;
    assert!(workflow.status < 300, "{}", workflow.body);
    let workflow_id = &string(workflow.body["workflow"].get("id").unwrap_or(&workflow.body["id"]));
    let stored = || to_value(&*w.workflows.service.require(workflow_id).unwrap());
    let nodes = stored()["nodes"].take();
    let block = rows(&nodes).iter().find(|node| node["type"] == "agent").unwrap();
    assert_eq!(block["config"]["profileId"], json!(profile_id), "stored by id");

    let at = json!({ "x": 0, "y": 0 });
    let other = json!({ "workflow": { "name": "Other", "project": project, "nodes": [
        { "id": "t", "type": "trigger.manual", "name": "Go", "position": at, "config": {} },
        { "id": "a", "type": "agent", "name": "Fix", "position": at, "config": fix("x", "prof-gone") },
    ], "edges": [] } });
    let missing = user(&w, "POST", workflow_routes::VALIDATE, Some(other)).await;
    let unknown = rows(&missing.body["problems"]).iter().filter(|problem| problem["code"] == "unknown_profile");
    assert_eq!(unknown.map(|problem| json!([problem["nodeId"], problem["severity"]])).collect::<Vec<_>>(), [json!(["a", "warning"])]);

    let uses = user(&w, "GET", &workflow_routes::profile_references(profile_id), None).await;
    let uses: Vec<_> = rows(&uses.body["workflows"]).iter().map(|usage| json!([usage["workflowId"], usage["name"]])).collect();
    assert_eq!(uses, [json!([workflow_id, "Nightly fix"])]);
    let route = session_profile_routes::profile(profile_id);
    let expecting = |uses: &str| format!("{route}?revision={revision}&expectWorkflowUses={uses}");
    let stale = user(&w, "DELETE", &expecting(""), None).await;
    assert_eq!(stale.status, 409);
    assert_eq!(stale.body["error"]["code"], "WORKFLOW_USES_CHANGED");
    assert_match!(stale.body["error"]["message"], "\"Nightly fix\"");
    assert_eq!(user(&w, "GET", &route, None).await.status, 200, "nothing deleted");
    assert_eq!(user(&w, "DELETE", &expecting(workflow_id), None).await.status, 200);
    assert_eq!(user(&w, "GET", &route, None).await.status, 404);
    // Now the block names a profile that is gone: its own validation says so.
    let after = user(&w, "POST", workflow_routes::VALIDATE, Some(json!({ "workflow": stored() }))).await;
    assert!(rows(&after.body["problems"]).iter().any(|problem| problem["code"] == "unknown_profile"), "{}", after.body);
    w.close().await.unwrap();
}
