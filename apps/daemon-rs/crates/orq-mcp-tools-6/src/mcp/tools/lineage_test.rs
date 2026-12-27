//! `fork_session` and `merge_back_session` for an external caller (full trust), ported from the pre-catalog definitions' tests (spec
//! §11): the fork cut by transcript turn number, the host's refusal passed through, one fork per call however often the host restarts
//! (the same commandId), a fork's merge back, and `resolve_merge_back` as `merge_back_session {mergeId, action}`. `get_session_lineage`
//! is `get_session`'s `lineage` (the sessions tests).

use super::lineage_family;
use orq_api_agent_chat_13::api_pkg::agent_chat::agent_chat_routes;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_3::mcp::fixtures::{chat_summary, head, snapshot, stamp, turn};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{CallContext, CallTurn, ScopeContext, ToolCaller};
use rt::abort::AbortController;
use rt::json::{self, Map, Value};
use serde::Serialize;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const GET: DaemonMethod = DaemonMethod::Get;
const POST: DaemonMethod = DaemonMethod::Post;

/// An external caller's context (full trust), as the executor builds it for `/mcp`.
fn external(api: &Rc<FakeDaemonApi>) -> CallContext {
    let scope = ScopeContext { api: api.clone(), signal: AbortController::new().signal(), now: Rc::new(|| 0), caller: ToolCaller::External };
    CallContext::new(scope, CallTurn::external())
}

async fn run(name: &str, args: Value, api: &Rc<FakeDaemonApi>) -> rt::Result<Value> {
    let tool = lineage_family().iter().find(|tool| tool.name == name).unwrap().clone();
    let result = tool.run(args.as_object().unwrap().clone(), external(api)).await?;
    Ok(result.as_object().unwrap().clone().into())
}

async fn fork(args: Value, api: &Rc<FakeDaemonApi>) -> Value {
    run("fork_session", args, api).await.unwrap()
}

async fn refusal(name: &str, args: Value, api: &Rc<FakeDaemonApi>) -> ToolError {
    run(name, args, api).await.unwrap_err().downcast_ref::<ToolError>().unwrap().clone()
}

async fn fork_refused(args: Value, api: &Rc<FakeDaemonApi>, code: &str, texts: &[&str]) {
    let refused = refusal("fork_session", args, api).await;
    assert_eq!(refused.code, code);
    for text in texts {
        assert!(refused.message.contains(text), "{text:?} in {:?}", refused.message);
    }
}

fn reply(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}

/// `value` with `over`'s keys.
fn with(value: impl Serialize, over: Value) -> Value {
    let mut value = json::to_value(&value);
    json::spread(value.as_object_mut().unwrap(), &over);
    value
}

fn chat(over: Value) -> Value {
    with(chat_summary(), over)
}

fn posts(api: &Rc<FakeDaemonApi>) -> Vec<Map<String, Value>> {
    api.calls.borrow().iter().filter(|call| call.method == POST).map(|call| call.body.as_ref().unwrap().as_object().unwrap().clone()).collect()
}

/// The last POST body without its minted commandId, which every call must carry.
fn last_body(api: &Rc<FakeDaemonApi>) -> Value {
    let mut body = posts(api).pop().unwrap();
    let id = json::delete(&mut body, "commandId");
    assert!(id.is_some_and(|id| id.is_string()), "a commandId is minted for the call");
    body.into()
}

fn harness() -> Rc<FakeDaemonApi> {
    let turns = json!([with(turn(), json!({ "turnId": "t1", "state": "completed" })), with(turn(), json!({ "turnId": "t2", "state": "completed" }))]);
    let thread = json!({ "kind": "snapshot", "thread": with(snapshot(), json!({ "turns": turns })) });
    let f1 = chat(json!({ "id": "f1", "title": "fork", "lineage": { "parentThreadId": "c1", "relation": "fork", "createdAt": stamp(1) } }));
    FakeDaemonApi::new()
        .on(GET, "/api/sessions", reply(200, json!([chat_summary(), f1])))
        .on(GET, "/api/sessions/c1/thread", reply(200, thread.clone()))
        .on(GET, "/api/sessions/f1/thread", reply(200, thread))
        .on(GET, "/api/registry", reply(200, json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [] })))
        .on(GET, "/api/agent/providers", reply(200, json!({ "hostInstanceId": "h", "providers": [] })))
        .on(GET, "/api/agent-accounts", reply(200, json!({ "accounts": [], "defaults": {} })))
}

fn forked(session: Value) -> DaemonResponse {
    reply(200, json!({ "session": session, "strategy": "native", "lineage": { "parentThreadId": "c1", "relation": "fork", "createdAt": "x" } }))
}

/// fork_session forks through a transcript turn number and returns the new session
#[rt::test]
async fn forks_through_a_transcript_turn_number() {
    let api = harness();
    api.on(POST, &agent_chat_routes::fork("c1"), forked(chat(json!({ "id": "f1" }))));
    let result = fork(json!({ "sessionId": "c1", "throughTurn": 1, "title": "B" }), &api).await;
    assert_eq!(result["strategy"], "native");
    assert_eq!(result["session"]["id"], "f1");
    // A tool's fork is unattended (Agent Profiles §5.5); no profileId: the original's.
    assert_eq!(last_body(&api), json!({ "unattended": true, "title": "B", "turnId": "t1", "role": "assistant" }));

    fork(json!({ "sessionId": "c1", "throughTurn": 0 }), &api).await;
    assert_eq!(last_body(&api), json!({ "unattended": true, "turnId": "t1", "role": "user" }));
    fork(json!({ "sessionId": "c1" }), &api).await;
    assert_eq!(last_body(&api), json!({ "unattended": true }), "default: the host picks the latest finished turn");
}

/// fork_session refuses a turn past the end, and passes the host's refusal through
#[rt::test]
async fn refuses_a_turn_past_the_end_and_passes_the_hosts_refusal() {
    let api = harness();
    fork_refused(json!({ "sessionId": "c1", "throughTurn": 3 }), &api, "INVALID_ARGUMENT", &["between 0 and 2"]).await;
    let refused = json!({ "error": { "code": "COMMAND_REJECTED", "message": "That reply is still being written." } });
    api.on(POST, &agent_chat_routes::fork("c1"), reply(409, refused));
    fork_refused(json!({ "sessionId": "c1" }), &api, "COMMAND_REJECTED", &["still being written"]).await;
}

/// `GET /api/session-profiles` as the daemon lists two profiles.
fn profiles() -> DaemonResponse {
    let ready = json!([{ "agent": "claude", "state": "ready", "updatedAt": "x" }]);
    reply(200, json!({ "profiles": [
        { "id": "prof-1", "name": "Video", "description": "", "revision": "3", "preparation": ready },
        { "id": "prof-2", "name": "Ops", "description": "", "revision": "1", "preparation": [] }
    ], "errors": [] }))
}

/// fork_session profile (Agent Profiles §5.5): by name or id, null or "global" for Global, omitted inherits; the result reports it
#[rt::test]
async fn profile_by_name_id_null_or_inherited() {
    let api = harness();
    api.on(GET, "/api/session-profiles", profiles());
    // The fork tab as the daemon then lists it: the named profile, else the parent's (prof-2).
    let profile = Rc::new(RefCell::new(Value::Null));
    let listed = profile.clone();
    api.on_fn(GET, "/api/sessions", move |_| {
        let lineage = json!({ "parentThreadId": "c1", "relation": "fork", "createdAt": stamp(1) });
        let f1 = chat(json!({ "id": "f1", "profileId": *listed.borrow(), "lineage": lineage }));
        Ok(reply(200, json!([chat(json!({ "profileId": "prof-2" })), f1])))
    });
    api.on_fn(POST, &agent_chat_routes::fork("c1"), move |call| {
        let id = call.body.as_ref().unwrap().get("profileId").cloned().unwrap_or(json!("prof-2"));
        profile.replace(id.clone());
        Ok(forked(chat(json!({ "id": "f1", "profileId": id }))))
    });
    let by_name = fork(json!({ "sessionId": "c1", "profile": "video" }), &api).await;
    assert_eq!(last_body(&api), json!({ "unattended": true, "profileId": "prof-1" }), "a name is matched case-insensitively and sent as its id");
    assert_eq!(by_name["session"]["chat"]["profile"], json!({ "id": "prof-1", "name": "Video" }));
    fork(json!({ "sessionId": "c1", "profile": "prof-2" }), &api).await;
    assert_eq!(last_body(&api), json!({ "unattended": true, "profileId": "prof-2" }));
    fork(json!({ "sessionId": "c1", "profile": null }), &api).await;
    assert_eq!(last_body(&api), json!({ "unattended": true, "profileId": null }));
    fork(json!({ "sessionId": "c1", "profile": "Global" }), &api).await;
    assert_eq!(last_body(&api), json!({ "unattended": true, "profileId": null }), "\"global\" is Global");
    let inherited = fork(json!({ "sessionId": "c1" }), &api).await;
    assert_eq!(last_body(&api), json!({ "unattended": true }), "omitted: the original's, chosen by the daemon");
    assert_eq!(inherited["session"]["chat"]["profile"], json!({ "id": "prof-2", "name": "Ops" }));
}

/// fork_session profile refusals: an unknown one is refused before anything is forked; a profile the daemon cannot prepare fails naming it
#[rt::test]
async fn profile_refusals() {
    let api = harness();
    api.on(GET, "/api/session-profiles", profiles());
    let unknown = ["No Agent Profile \"Nope\"", "\"Video\", \"Ops\""];
    fork_refused(json!({ "sessionId": "c1", "profile": "Nope" }), &api, "PROFILE_NOT_FOUND", &unknown).await;
    assert!(posts(&api).is_empty(), "nothing forked");
    let not_ready = json!({ "error": { "code": "PROFILE_NOT_READY", "message": "The MCP server \"slack\" has no command." } });
    api.on(POST, &agent_chat_routes::fork("c1"), reply(409, not_ready));
    let named = "Agent Profile \"Video\" could not be used, so nothing was forked: The MCP server \"slack\" has no command.";
    fork_refused(json!({ "sessionId": "c1", "profile": "Video" }), &api, "PROFILE_NOT_READY", &[named]).await;
    // Inherited: a parent whose profile is gone fails the (unattended) fork too, naming the profile by id when no name is known.
    api.on(GET, "/api/sessions", reply(200, json!([chat(json!({ "profileId": "prof-gone" }))])));
    let gone = json!({ "code": "PROFILE_NOT_FOUND", "message": "No Agent Profile \"prof-gone\"." });
    api.on(POST, &agent_chat_routes::fork("c1"), reply(400, gone));
    fork_refused(json!({ "sessionId": "c1" }), &api, "PROFILE_NOT_FOUND", &["Agent Profile \"prof-gone\" could not be used"]).await;
}

// "Continue in another agent": `agent`, `model`, `options`, `accountId`, checked as create_session checks them.

fn agents() -> Value {
    let agent = |id: &str, name: &str, enabled: bool| {
        json!({ "id": id, "kind": "agent", "name": name, "bin": [id], "enabled": enabled, "installState": "idle", "chat": { "adapter": id } })
    };
    let agents = [agent("claude", "Claude Code", true), agent("codex", "Codex", true), agent("grok", "Grok Build", false)];
    json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": agents })
}

fn providers() -> Value {
    let effort = json!({ "optionDescriptors": [{ "id": "effort", "label": "Effort", "type": "select",
        "options": [{ "id": "medium", "label": "Medium", "isDefault": true }, { "id": "high", "label": "High" }] }] });
    let row = |id: &str, models: Value| {
        json!({ "id": id, "refIds": [id], "installed": true, "version": "1", "status": "ready", "auth": { "status": "authenticated" }, "checkedAt": stamp(0),
            "slashCommands": [], "skills": [], "models": models,
            "capabilities": { "sessionModelSwitch": "in-session", "supportsConversationRollback": true, "showPlanModeToggle": true, "reportsContextWindow": true,
                "compaction": { "type": "native" } } })
    };
    let claude = json!([{ "slug": "opus", "name": "Opus", "isDefault": true, "capabilities": effort }, { "slug": "sonnet", "name": "Sonnet", "capabilities": effort }]);
    let codex =
        json!([{ "slug": "gpt-5-codex", "name": "GPT-5 Codex", "isDefault": true, "capabilities": effort }, { "slug": "gpt-5", "name": "GPT-5", "capabilities": effort }]);
    json!({ "hostInstanceId": "h", "providers": [row("claude", claude), row("codex", codex)] })
}

fn accounts() -> Value {
    let account = |id: &str, agent: &str, label: &str| {
        json!({ "id": id, "agent": agent, "label": label, "email": null, "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) })
    };
    let accounts = [account("cx-1", "codex", "codex one"), account("cl-2", "claude", "claude two")];
    json!({ "accounts": accounts, "defaults": { "claude": null, "codex": "cx-1", "grok": null } })
}

fn handoff() -> Value {
    json!({ "carried": 3, "total": 4, "bytes": 2_048 })
}

fn continuing() -> Rc<FakeDaemonApi> {
    let opus = json!({ "modelSelection": { "model": "opus", "options": [{ "id": "effort", "value": "high" }] } });
    harness()
        .on(GET, "/api/registry", reply(200, agents()))
        .on(GET, "/api/agent/providers", reply(200, providers()))
        .on(GET, "/api/agent-accounts", reply(200, accounts()))
        .on(GET, &agent_chat_routes::thread_head("c1"), reply(200, json!({ "head": with(head(), opus) })))
        .on_fn(POST, &agent_chat_routes::fork("c1"), |call| {
            let body = call.body.as_ref().unwrap();
            let (ref_id, account_id) = (body.get("refId"), body.get("accountId"));
            let session = chat(json!({ "id": "f1", "refId": ref_id.unwrap_or(&json!("claude")), "accountId": account_id.unwrap_or(&json!("")) }));
            if ref_id.is_none() && account_id.is_none() {
                return Ok(forked(session));
            }
            let lineage = json!({ "parentThreadId": "c1", "relation": "fork", "createdAt": "x", "sourceAgent": "claude" });
            Ok(reply(200, json!({ "session": session, "strategy": "transcript", "lineage": lineage, "handoff": handoff() })))
        })
}

/// fork_session continues in another agent: its model (named, else its default), options and account
#[rt::test]
async fn continues_in_another_agent() {
    let api = continuing();
    let args = json!({ "sessionId": "c1", "agent": "codex", "model": "gpt-5", "options": { "effort": "high" }, "accountId": "cx-1" });
    let result = fork(args, &api).await;
    let selection = json!({ "model": "gpt-5", "options": [{ "id": "effort", "value": "high" }] });
    assert_eq!(last_body(&api), json!({ "unattended": true, "refId": "codex", "accountId": "cx-1", "modelSelection": selection }));
    assert_eq!(result["strategy"], "transcript");
    assert_eq!(result["agent"], "codex");
    assert_eq!(result["accountId"], "cx-1");
    assert_eq!(result["model"], "gpt-5");
    assert_eq!(result["handoff"], handoff());
    assert_eq!(result["lineage"]["sourceAgent"], "claude");

    // No model named: the agent's launch default, never the parent's (another catalogue).
    fork(json!({ "sessionId": "c1", "agent": "codex" }), &api).await;
    assert_eq!(last_body(&api), json!({ "unattended": true, "refId": "codex", "modelSelection": { "model": "gpt-5-codex", "options": [] } }));
}

/// fork_session on the same agent: a model alone forks natively on it; another account continues by transcript
#[rt::test]
async fn same_agent_model_or_account() {
    let api = continuing();
    fork(json!({ "sessionId": "c1", "model": "sonnet" }), &api).await;
    let selection = json!({ "model": "sonnet", "options": [{ "id": "effort", "value": "high" }] });
    // The parent's options survive a model its catalogue accepts them for.
    assert_eq!(last_body(&api), json!({ "unattended": true, "modelSelection": selection }));
    let account_only = fork(json!({ "sessionId": "c1", "accountId": "cl-2" }), &api).await;
    assert_eq!(last_body(&api), json!({ "unattended": true, "accountId": "cl-2" }));
    assert_eq!(account_only["strategy"], "transcript");
    fork(json!({ "sessionId": "c1", "agent": "claude" }), &api).await;
    assert_eq!(last_body(&api), json!({ "unattended": true }), "naming the parent's own agent is an ordinary fork");
}

/// fork_session refuses an unknown or unavailable agent, a model or account it does not have — before anything is forked
#[rt::test]
async fn refuses_a_bad_target_before_forking() {
    let api = continuing();
    let cases = [
        (json!({ "sessionId": "c1", "agent": "gemini" }), "Unknown agent \"gemini\""),
        (json!({ "sessionId": "c1", "agent": "grok" }), "not available on this host"),
        (json!({ "sessionId": "c1", "agent": "codex", "model": "opus" }), "Unknown model \"opus\" for codex"),
        (json!({ "sessionId": "c1", "agent": "codex", "accountId": "cl-2" }), "not usable with codex"),
        (json!({ "sessionId": "c1", "agent": "codex", "options": { "effort": "ludicrous" } }), ""),
    ];
    for (args, text) in cases {
        fork_refused(args, &api, "INVALID_ARGUMENT", &[text]).await;
    }
    assert!(posts(&api).is_empty(), "nothing forked");
}

/// merge_back_session sends the fork's text and reports the delivery; a session that is no fork is refused
#[rt::test]
async fn merge_back_sends_the_forks_text() {
    let api = harness();
    let merged = json!({ "parentSessionId": "c1", "delivery": "queued", "mergeId": "m1" });
    api.on(POST, &agent_chat_routes::merge_back("f1"), reply(200, merged.clone()));
    let result = run("merge_back_session", json!({ "sessionId": "f1", "text": "Use B." }), &api).await.unwrap();
    assert_eq!(result, merged);
    assert_eq!(last_body(&api), json!({ "text": "Use B." }));
    run("merge_back_session", json!({ "sessionId": "f1" }), &api).await.unwrap();
    assert_eq!(last_body(&api), json!({}));
    let sent = posts(&api).len();
    assert_eq!(refusal("merge_back_session", json!({ "sessionId": "c1", "text": "x" }), &api).await.code, "INVALID_ARGUMENT");
    assert_eq!(posts(&api).len(), sent, "nothing was sent");
}

/// fork_session re-sends the SAME commandId while the host restarts, so a retry is one fork
#[rt::test(paused)]
async fn a_retry_is_one_fork() {
    let api = harness();
    let attempts = Cell::new(0);
    api.on_fn(POST, &agent_chat_routes::fork("c1"), move |_| {
        attempts.set(attempts.get() + 1);
        Ok(if attempts.get() == 1 {
            reply(503, json!({ "error": { "code": "HOST_UNAVAILABLE", "message": "restarting" } }))
        } else {
            forked(chat(json!({ "id": "f1" })))
        })
    });
    fork(json!({ "sessionId": "c1" }), &api).await;
    let ids: Vec<_> = posts(&api).iter().map(|body| body["commandId"].clone()).collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], ids[1]);
}

/// resolve_merge_back is merge_back_session {mergeId, action}: deliver or discard a pending merge
#[rt::test]
async fn merge_id_and_action_act_on_a_pending_merge() {
    let api = harness();
    api.on_fn(POST, &agent_chat_routes::merge_back_item("c1", "m1"), |call| {
        let outcome = if call.body.as_ref().unwrap()["action"] == "deliver" { "sent" } else { "discarded" };
        Ok(reply(200, json!({ "mergeId": "m1", "outcome": outcome })))
    });
    for (action, outcome) in [("deliver", "sent"), ("discard", "discarded")] {
        let result = run("merge_back_session", json!({ "sessionId": "c1", "mergeId": "m1", "action": action }), &api).await.unwrap();
        assert_eq!(result, json!({ "mergeId": "m1", "outcome": outcome }));
    }
}

/// An answer TS only spreads is never a failure: a merge that landed with an empty answer must not be sent again.
#[rt::test]
async fn a_merge_that_landed_with_no_answer_is_no_failure() {
    let api = harness();
    api.on(POST, &agent_chat_routes::merge_back("f1"), reply(204, Value::Null));
    api.on(POST, &agent_chat_routes::merge_back_item("c1", "m1"), reply(204, Value::Null));
    for args in [json!({ "sessionId": "f1", "text": "Use B." }), json!({ "sessionId": "c1", "mergeId": "m1", "action": "deliver" })] {
        assert_eq!(run("merge_back_session", args, &api).await.unwrap(), json!({}));
    }
}
