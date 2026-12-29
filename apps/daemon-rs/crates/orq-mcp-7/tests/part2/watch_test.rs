//! Port of apps/daemon/src/mcp/tools/watch.test.ts
//!
//! `wait_for_session` for an external caller (full trust; a timeout is `timeoutSeconds`): flagged sessions after the cursor, newest
//! attention first; `after` defaults to now; the session and project filters; argument checks before any lookup. A wait that must time out
//! runs on a clock that jumps an hour per read (no real waiting). A chat's wait with `after` marks another chat's words as untrusted.
use crate::support::*;
use orq_api_5::api_pkg::{SessionActivity, SessionActivityState, SessionAttention, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ThreadHead, ThreadItem, ThreadMessageRole, ThreadSnapshotPayload, Turn, TurnState, UNTRUSTED_NOTICE, agent_chat_routes,
};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_3::mcp::fixtures::{chat_summary, head, message, snapshot, stamp, turn};
use orq_mcp_3::mcp::testing::{FakeDaemonApi, bus_event};
use orq_mcp_7::mcp::executor::audience_schema;
use orq_mcp_catalog_1::mcp::catalog::contract::{Audience, CallContext, CallTurn, NowFn, ScopeContext, ToolCaller};
use orq_mcp_tools_3::mcp::tools::watch::wait_for_session_tool;
use rt::abort::AbortSignal;
use rt::Deferred;
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;
use zod::z;

fn now() -> i64 {
    rt::date::parse("2026-09-22T12:00:00.000Z") as i64
}
fn fixed() -> NowFn {
    Rc::new(now)
}
/// A clock that jumps an hour on every read: a wait measured by it is over at its first check.
fn racing() -> NowFn {
    let t = Cell::new(now());
    Rc::new(move || {
        t.set(t.get() + 3_600_000);
        t.get()
    })
}

/// The external tool, its arguments parsed as the executor parses them (defaults applied).
async fn run_at(args: Value, api: &Rc<FakeDaemonApi>, now: NowFn) -> rt::Result<Value> {
    let tool = wait_for_session_tool();
    let args = audience_schema(&tool, Audience::External).parse(&args)?;
    let base = ScopeContext { api: api.clone() as Rc<dyn DaemonApi>, signal: AbortSignal::never(), now, caller: ToolCaller::External };
    let result = tool.run(args.as_object().unwrap().clone(), CallContext::new(base, CallTurn::external())).await?;
    Ok(Value::Object(result.as_object().expect("a JSON answer").clone()))
}
async fn run(args: Value, api: &Rc<FakeDaemonApi>) -> rt::Result<Value> {
    run_at(args, api, fixed()).await
}

fn api(sessions: Vec<SessionSummary>) -> Rc<FakeDaemonApi> {
    let claude = json!({
        "id": "claude", "kind": "agent", "name": "Claude Code", "bin": ["claude"], "enabled": true, "installState": "idle", "chat": { "adapter": "claude" }
    });
    let api = FakeDaemonApi::new();
    api.serve("GET", "/api/sessions", 200, sessions)
        .serve("GET", "/api/registry", 200, json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [claude] }))
        .serve("GET", "/api/agent-accounts", 200, json!({ "accounts": [], "defaults": {} }))
        .serve("GET", "/api/agent/providers", 503, Value::Null);
    api
}

/// A chat whose turn ended, unseen, at `at`.
fn finished(id: &str, at: &str) -> SessionSummary {
    let activity = SessionActivity {
        state: SessionActivityState::Idle,
        attention: Some(SessionAttention::Finished),
        last_output_at: None,
        needs_attention_at: Some(Some(at.into())),
    };
    SessionSummary { id: id.into(), activity: Some(activity), ..chat_summary() }
}

fn ids(result: &Value) -> Vec<&str> {
    result["sessions"].as_array().unwrap().iter().map(|session| session["id"].as_str().unwrap()).collect()
}

/// wait_for_session returns flagged sessions after the cursor, newest first, with a new cursor
#[rt::test]
async fn returns_flagged_sessions_after_the_cursor() {
    let mut b = finished("b", &stamp(7));
    b.chat.has_pending_approvals = Some(true);
    let activity = b.activity.as_mut().unwrap();
    (activity.state, activity.attention) = (SessionActivityState::Waiting, Some(SessionAttention::NeedsInput));
    let r = run_at(json!({ "after": stamp(1), "timeoutSeconds": 1 }), &api(vec![finished("a", &stamp(5)), b]), racing()).await.unwrap();
    let rows: Vec<_> = r["sessions"].as_array().unwrap().iter().map(|session| (session["id"].as_str().unwrap(), session["reason"].as_str().unwrap())).collect();
    assert_eq!(rows, [("b", "approval"), ("a", "completed")]);
    assert_eq!((&r["cursor"], &r["timedOut"]), (&json!(stamp(7)), &json!(false)));
}

/// wait_for_session orders by the attention instant, newest first, a tie going to the newer tab
#[rt::test]
async fn orders_by_the_attention_instant() {
    let older = SessionSummary { created_at: stamp(0), ..finished("older", &stamp(6)) };
    let newer = SessionSummary { created_at: stamp(2), ..finished("newer", &stamp(6)) };
    // 2026-09-21T23:00:05Z: the oldest instant of the three, yet the greatest string.
    let offset = finished("offset", "2026-09-22T01:00:05.000+02:00");
    let args = json!({ "after": "2026-09-21T00:00:00.000Z", "timeoutSeconds": 1 });
    let r = run_at(args, &api(vec![offset, older, newer]), racing()).await.unwrap();
    assert_eq!(ids(&r), ["newer", "older", "offset"]);
    assert_eq!(r["cursor"], stamp(6));
}

/// wait_for_session defaults `after` to now, honours session and project filters, and rejects both
#[rt::test]
async fn defaults_after_to_now_and_filters() {
    let stale = finished("a", &stamp(5));
    let second = json!({ "timeoutSeconds": 1 });
    let r = run_at(second, &api(vec![stale.clone()]), racing()).await.unwrap();
    assert_eq!(r["timedOut"], true, "an old finish before `now` does not count");
    let fresh = finished("a", "2026-09-22T12:00:01.000Z");
    // A barrier, not a sleep: the watch subscribes before its first read, so the first read made while a listener is registered is the
    // watch's own. That read still returns the stale list, so only the bus event can end the wait before its timeout, and the event lands
    // while the watch holds no session yet: a `session.updated` carries the whole summary, which the watch takes as it comes. The list
    // turns fresh for the settle window's re-read, which confirms the hit.
    let watching: Deferred<()> = Deferred::new();
    let live = api(vec![stale.clone()]);
    {
        let (weak, watching, stale) = (Rc::downgrade(&live), watching.clone(), stale.clone());
        live.serve_fn("GET", "/api/sessions", move |_| {
            if weak.upgrade().is_some_and(|api| api.listener_count() > 0) {
                watching.resolve(());
            }
            reply(200, vec![stale.clone()])
        });
    }
    let waiting = rt::spawn({
        let live = live.clone();
        async move { run(json!({ "sessionId": "a", "timeoutSeconds": 1 }), &live).await }
    });
    watching.promise().await;
    live.serve("GET", "/api/sessions", 200, vec![fresh.clone()]);
    live.emit(&bus_event("session.updated", &fresh));
    let r = waiting.await.unwrap();
    assert_eq!(ids(&r), ["a"]);
    assert_eq!(r["cursor"], "2026-09-22T12:00:01.000Z");

    let root = Root::new("mcp-watch-", &["acme/api"]);
    let elsewhere = SessionSummary { project_path: "/w/other".into(), ..fresh.clone() };
    let project = api(vec![elsewhere.clone()]);
    project.set_roots(&root.path);
    let in_project = json!({ "project": "acme/api", "after": stamp(0), "timeoutSeconds": 1 });
    let r = run_at(in_project.clone(), &project, racing()).await.unwrap();
    assert_eq!(r["timedOut"], true, "another project's session is not watched");
    let r = run_at(json!({ "after": stamp(0), "timeoutSeconds": 1 }), &project, racing()).await.unwrap();
    assert_eq!(r["timedOut"], false);
    let here = SessionSummary { id: "h".into(), project_path: root.join("acme/api"), ..fresh };
    let mixed = api(vec![elsewhere, here]);
    mixed.set_roots(&root.path);
    assert_eq!(ids(&run_at(in_project, &mixed, racing()).await.unwrap()), ["h"], "the project's own session is returned");
    let both = json!({ "sessionId": "a", "project": "x/y", "timeoutSeconds": 1 });
    assert_eq!(error_code(run(both, &api(vec![stale.clone()])).await), "INVALID_ARGUMENT");
    assert_eq!(error_code(run(json!({ "sessionId": "zz", "timeoutSeconds": 1 }), &api(vec![stale])).await), "SESSION_NOT_FOUND");
}

/// wait_for_session checks `after` before any lookup and never reads an empty id or project as absent
#[rt::test]
async fn checks_after_before_any_lookup() {
    assert_eq!(error_code(run(json!({ "after": "yesterday", "timeoutSeconds": 1 }), &api(vec![])).await), "INVALID_ARGUMENT");
    let unknown = json!({ "sessionId": "zz", "after": "yesterday", "timeoutSeconds": 1 });
    assert_eq!(error_code(run(unknown, &api(vec![])).await), "INVALID_ARGUMENT", "a bad `after` is reported even for an unknown session");
    let input = z::object(wait_for_session_tool().input.clone());
    assert!(input.safe_parse(&json!({ "sessionId": "" })).is_err(), "the schema refuses an empty sessionId");
    assert_eq!(error_code(run(json!({ "project": "", "timeoutSeconds": 1 }), &api(vec![])).await), "PROJECT_NOT_FOUND");
}

/// wait_for_session from a chat with `after`: a failed turn's error is another chat's words, so the notice comes with it
#[rt::test]
async fn a_chats_wait_notices_another_chats_error() {
    let root = Root::new("mcp-watch-", &["acme/api"]);
    let project = root.join("acme/api");
    let live = api(vec![SessionSummary { project_path: project.clone(), ..finished("peer", &stamp(7)) }]);
    live.set_roots(&root.path);
    let thread = ThreadSnapshotPayload {
        head: ThreadHead { id: "peer".into(), ..head() },
        items: vec![ThreadItem::Message(Rc::new(message(ThreadMessageRole::User, "go")))],
        turns: vec![Turn { state: TurnState::Failed, error_message: Some("the provider refused".into()), ..turn() }],
        ..snapshot()
    };
    live.serve("GET", &agent_chat_routes::thread("peer"), 200, json!({ "kind": "snapshot", "thread": thread }));
    let args = json!({ "sessionId": "peer", "after": stamp(1), "timeoutSeconds": 1 });
    let r = run_tool(&wait_for_session_tool(), &live, chat_of(&project).into(), args).await.unwrap();
    assert_eq!(r.get("reply"), None);
    assert_eq!(r["error"], "the provider refused");
    assert_eq!(r["notice"], UNTRUSTED_NOTICE);
}
