//! Port of apps/daemon/src/mcp/tools/messages.test.ts
//!
//! The send and read paths of the conversation family's tools, ported from the pre-catalog definitions' tests (spec §11:
//! `send_message {wait, timeoutMs}` is `{reply, timeoutSeconds}`, `implement_plan` is `send_message {implementPlan: true}`;
//! `read_transcript` is the sessions family's):
//! - `wait: false` is the external `reply: "none"`, unchanged: a working session is steered;
//! - `wait: true` on a turn the message steers or starts, waited on itself, is the old semantics an OLD agent host's
//!   `thread_send {wait}` keeps (spec §14.1, `legacy_alias`): the tests drive it as that alias's call (a chat caller whose provenance
//!   passes the text through, so the posted input is the message itself); an external `reply: "wait"` queues instead
//!   (`conversation.chat.test.ts`);
//! - a `/goal` the host runs (Codex) is the external `reply: "wait"` / `"none"` ([`goal`]).
use super::{create_session_tool, send_message_tool};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CausedBy, HistoryCursor, RuntimeMode, ThreadItem, ThreadMessageRole, agent_chat_routes, encode_history_cursor,
};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonResponse, UploadAttachmentResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::result_bytes;
use orq_mcp_3::mcp::fixtures::{self, WF, chat_summary, shell_summary, stamp, workflow_roster};
use orq_mcp_3::mcp::testing::{FakeDaemonApi, bus_event};
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, CallContext, CallTurn, NowFn, ScopeContext, ThreadCaller, ToolCaller};
use orq_mcp_tools_3::mcp::tools::sessions::sessions_family;
use rt::abort::{AbortController, AbortSignal};
use rt::json::{self, Map, Value};
use rt::promise::{Deferred, after_microtasks};
use rt::testing::{TempDir, temp_dir};
use rt::{Promise, Result, date, fs, str16, time};
use serde::Serialize;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use zod::Schema;

const SESSIONS: &str = "/api/sessions";
const THREAD: &str = "/api/sessions/c1/thread";
const TURN: &str = "/api/sessions/c1/turn";
const PROVIDERS: &str = "/api/agent/providers";

// --- Fixtures as JSON, each with TS's `over` spread on it ---

fn with(base: impl Serialize, over: Value) -> Value {
    let mut base = json::to_value(&base);
    json::spread(base.as_object_mut().unwrap(), &over);
    base
}

fn chat(over: Value) -> Value {
    with(chat_summary(), over)
}

fn snapshot(over: Value) -> Value {
    with(fixtures::snapshot(), over)
}

fn head(over: Value) -> Value {
    with(fixtures::head(), over)
}

fn turn(over: Value) -> Value {
    with(fixtures::turn(), over)
}

fn message(role: ThreadMessageRole, text: &str, over: Value) -> Value {
    with(ThreadItem::from(fixtures::message(role, text)), over)
}

fn user(text: &str, over: Value) -> Value {
    message(ThreadMessageRole::User, text, over)
}

fn assistant(text: &str, over: Value) -> Value {
    message(ThreadMessageRole::Assistant, text, over)
}

fn activity(kind: &str, payload: Value, over: Value) -> Value {
    with(ThreadItem::from(fixtures::activity(kind, payload)), over)
}

/// The completed turn `t<n>`, from `stamp(from)` to the next.
fn completed(n: i64, from: i64) -> Value {
    turn(json!({ "turnId": format!("t{n}"), "turnCount": n, "requestedAt": stamp(from), "startedAt": stamp(from), "completedAt": stamp(from + 1) }))
}

/// A summary's latest turn.
fn latest(turn_id: &str, state: &str, started: i64, completed: Option<i64>) -> Value {
    json!({ "turnId": turn_id, "state": state, "startedAt": stamp(started), "completedAt": completed.map(stamp) })
}

fn done() -> Value {
    chat(json!({ "latestTurn": latest("t2", "completed", 2, Some(3)) }))
}

/// t2 running, a question flagged on it.
fn stale_question() -> Value {
    chat(json!({ "chatSessionStatus": "running", "hasPendingUserInput": true, "latestTurn": latest("t2", "running", 2, None) }))
}

fn command_approval() -> Value {
    json!({ "approvals": [{ "requestId": "r1", "requestKind": "command", "createdAt": stamp(5) }], "userInputs": [] })
}

fn png() -> Value {
    json!([{ "name": "a.png", "base64": rt::base64::encode("png") }])
}

// --- The fake routes every test shares ---

fn registry() -> Value {
    json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [
        { "id": "claude", "kind": "agent", "name": "Claude Code", "bin": ["claude"], "enabled": true, "installState": "idle", "chat": { "adapter": "claude" } },
        { "id": "grok", "kind": "agent", "name": "Grok Build", "bin": ["grok"], "enabled": false, "installState": "idle", "chat": { "adapter": "grok" } }
    ] })
}

fn providers() -> Value {
    json!({ "hostInstanceId": "h", "providers": [{ "id": "claude", "refIds": ["claude"], "installed": true, "version": "2", "status": "ready",
        "auth": { "status": "authenticated" }, "checkedAt": stamp(0), "slashCommands": [], "skills": [],
        "capabilities": { "sessionModelSwitch": "in-session", "supportsConversationRollback": true, "showPlanModeToggle": true, "reportsContextWindow": true,
            "compaction": { "type": "slash-command", "command": "/compact" } },
        "models": [
            { "slug": "default", "name": "Default", "isDefault": true, "capabilities": { "optionDescriptors": [
                { "id": "effort", "label": "Effort", "type": "select", "options": [{ "id": "medium", "label": "Medium", "isDefault": true }, { "id": "high", "label": "High" }] }
            ] } },
            { "slug": "haiku", "name": "Haiku", "capabilities": null }
        ] }] })
}

fn accounts() -> Value {
    json!({ "accounts": [
        { "id": "acc-1", "agent": "claude", "label": "jasperclaude", "email": null, "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) },
        { "id": "acc-2", "agent": "codex", "label": "e@x.io", "email": "e@x.io", "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) }
    ], "defaults": { "claude": "acc-1", "codex": "acc-2", "grok": null } })
}

fn reply(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}

fn ok(body: Value) -> DaemonResponse {
    reply(200, body)
}

fn accepted(seq: i64) -> DaemonResponse {
    ok(json!({ "seq": seq }))
}

// --- Clocks and turns of the event loop ---

fn noon() -> i64 {
    date::parse_ms("2026-09-22T12:00:00.000Z").unwrap()
}

/// A clock the test moves.
fn clock() -> (Rc<Cell<i64>>, NowFn) {
    let at = Rc::new(Cell::new(noon()));
    let read = at.clone();
    (at, Rc::new(move || read.get()))
}

/// A clock that jumps an hour on every read: a wait measured by it is over at its first check, with no real waiting.
fn racing() -> NowFn {
    let at = Cell::new(noon());
    Rc::new(move || {
        at.set(at.get() + 3_600_000);
        at.get()
    })
}

/// One macrotask turn. The tools run on in-process fakes, so a single yield parks one wherever it waits.
async fn tick() {
    after_microtasks(50).await;
}

/// `n` macrotask turns: long enough for a loop that re-reads once per macrotask to show itself.
async fn ticks(n: usize) {
    for _ in 0..n {
        tick().await;
    }
}

/// What these tests hand a tool: the daemon API, the call's signal and clock.
#[derive(Clone)]
struct ToolContext {
    api: Rc<FakeDaemonApi>,
    signal: AbortSignal,
    now: NowFn,
}

impl ToolContext {
    fn call(&self, caller: ToolCaller) -> CallContext {
        let base = ScopeContext { api: self.api.clone(), signal: self.signal.clone(), now: self.now.clone(), caller };
        CallContext::new(base, CallTurn::external())
    }

    /// An external caller (full trust), as the executor builds it for `/mcp`.
    fn external(&self) -> CallContext {
        self.call(ToolCaller::External)
    }

    /// An old host's `thread_send {wait: true}` (spec §14.1): a chat caller in Full access, the alias's old semantics.
    fn legacy_wait(&self) -> CallContext {
        let caller = ThreadCaller {
            thread_id: "me".into(),
            title: "Old host chat".into(),
            project_path: String::new(),
            workspace: String::new(),
            cwd: "/tmp".into(),
            box_paths: None,
            project_box_id: None,
            agent_id: AgentAdapterId::Claude,
            call_id: "call-1".into(),
            runtime_mode: RuntimeMode::FullAccess,
            planning: false,
            workflow_owned: false,
            exchange: None,
            delivered: None,
        };
        CallContext { legacy_alias: Some("thread_send".into()), ..self.call(caller.into()) }
    }

    fn at(&self, now: NowFn) -> Self {
        Self { now, ..self.clone() }
    }
}

struct Harness {
    _root: TempDir,
    api: Rc<FakeDaemonApi>,
    ctx: ToolContext,
    project_path: String,
}

impl Harness {
    fn place(&self, session: Value) -> Value {
        place(&self.project_path, session)
    }

    fn thread(&self, snap: Value) -> DaemonResponse {
        thread(&self.project_path, snap)
    }

    /// `session.updated`, in the harness's project.
    fn publish(&self, session: Value) {
        self.api.emit(&bus_event("session.updated", self.place(session)));
    }

    fn posts(&self) -> usize {
        self.api.calls.borrow().iter().filter(|call| call.method == DaemonMethod::Post).count()
    }

    fn reads(&self, path: &str) -> usize {
        self.api.calls.borrow().iter().filter(|call| call.path == path).count()
    }

    /// The thread route answering `before` until the turn is posted (answered `seq`), then `after`.
    fn thread_after_post(&self, before: Value, after: Value, seq: i64) -> Rc<Cell<bool>> {
        let posted = Rc::new(Cell::new(false));
        let post = posted.clone();
        self.api.on_fn(DaemonMethod::Post, TURN, move |_| {
            post.set(true);
            Ok(accepted(seq))
        });
        self.thread_when(&posted, before, after);
        posted
    }

    /// The thread route answering `before`, and `after` once `flag` is up.
    fn thread_when(&self, flag: &Rc<Cell<bool>>, before: Value, after: Value) {
        let (flag, before, after) = (flag.clone(), self.thread(before), self.thread(after));
        self.api.on_fn(DaemonMethod::Get, THREAD, move |_| Ok(if flag.get() { after.clone() } else { before.clone() }));
    }

    /// The list answering what is in the cell, as in production it answers what the bus last published.
    fn listing(&self, session: Value) -> Rc<RefCell<Value>> {
        let listed = Rc::new(RefCell::new(self.place(session)));
        let read = listed.clone();
        self.api.on_fn(DaemonMethod::Get, SESSIONS, move |_| Ok(ok(json!([*read.borrow()]))));
        listed
    }

    /// Uploads answered with `att-1`, after `during`.
    fn on_upload(&self, during: impl Fn(&Rc<FakeDaemonApi>) + 'static) {
        let api = Rc::downgrade(&self.api);
        self.api.on_upload(move |_, meta, bytes| {
            during(&api.upgrade().unwrap());
            let value = json!({ "type": "image", "id": "att-1", "name": meta.name, "mimeType": meta.r#type, "sizeBytes": bytes.len() });
            UploadAttachmentResponse { status: 200, value }
        });
    }
}

fn place(project_path: &str, session: Value) -> Value {
    with(session, json!({ "projectPath": project_path, "cwd": project_path }))
}

fn thread(project_path: &str, snap: Value) -> DaemonResponse {
    let head = place(project_path, snap["head"].clone());
    ok(json!({ "kind": "snapshot", "thread": with(snap, json!({ "head": head })) }))
}

async fn harness(sessions: Vec<Value>, snap: Value) -> Harness {
    let root = temp_dir("mcp-msg-");
    let project_path = root.join("acme/api");
    fs::mkdir(&project_path, fs::MkdirOptions::RECURSIVE).await.unwrap();
    let api = FakeDaemonApi::new();
    api.set_roots(root.path());
    api.on(DaemonMethod::Get, SESSIONS, ok(sessions.into_iter().map(|s| place(&project_path, s)).collect()))
        .on(DaemonMethod::Get, THREAD, thread(&project_path, snap))
        .on(DaemonMethod::Get, "/api/registry", ok(registry()))
        .on(DaemonMethod::Get, PROVIDERS, ok(providers()))
        .on(DaemonMethod::Get, "/api/agent-accounts", ok(accounts()));
    let ctx = ToolContext { api: api.clone(), signal: AbortController::new().signal(), now: clock().1 };
    Harness { _root: root, api, ctx, project_path }
}

async fn plain() -> Harness {
    harness(vec![chat(json!({})), json::to_value(&shell_summary())], snapshot(json!({}))).await
}

// --- The tools ---

type Answer = Map<String, Value>;

fn run(tool: AnyOrquesterTool, args: Value, ctx: CallContext) -> Promise<Result<Answer>> {
    let Value::Object(args) = args else { panic!("arguments are an object") };
    rt::spawn(async move { Ok(tool.run(args, ctx).await?.as_object().unwrap().clone()) })
}

/// `{wait, timeoutMs}` as `{reply, timeoutSeconds}`; `true` when it waits.
fn reply_args(args: Value) -> (bool, Value) {
    let mut args = args;
    let fields = args.as_object_mut().unwrap();
    let wait = json::delete(fields, "wait") == Some(json!(true));
    let timeout_ms = json::delete(fields, "timeoutMs").unwrap().as_f64().unwrap();
    fields.insert("reply".into(), json!(if wait { "wait" } else { "none" }));
    if wait {
        fields.insert("timeoutSeconds".into(), json!((timeout_ms / 1000.0).ceil().max(1.0) as i64));
    }
    (wait, args)
}

fn send(ctx: &ToolContext, args: Value) -> Promise<Result<Answer>> {
    let (wait, args) = reply_args(args);
    run(send_message_tool(), args, if wait { ctx.legacy_wait() } else { ctx.external() })
}

/// A Codex `/goal` the host runs: the external tool, `wait` as `reply: "wait"`.
fn goal(ctx: &ToolContext, args: Value) -> Promise<Result<Answer>> {
    run(send_message_tool(), reply_args(args).1, ctx.external())
}

fn implement_plan(ctx: &ToolContext) -> Promise<Result<Answer>> {
    run(send_message_tool(), json!({ "sessionId": "c1", "implementPlan": true, "reply": "none" }), ctx.external())
}

fn read_transcript_tool() -> AnyOrquesterTool {
    sessions_family().iter().find(|tool| tool.name == "read_transcript").unwrap().clone()
}

fn read_transcript(ctx: &ToolContext, over: Value) -> Promise<Result<Answer>> {
    let args = json!({ "sessionId": "c1", "turns": 3, "include": ["tools", "activity"], "maxChars": 40_000 });
    run(read_transcript_tool(), with(args, over), ctx.external())
}

fn read_transcript_schema() -> Schema {
    zod::mcp::object_from_shape(&read_transcript_tool().input)
}

async fn refusal(call: Promise<Result<Answer>>) -> ToolError {
    call.await.expect_err("refused").downcast_ref::<ToolError>().expect("a ToolError").clone()
}

fn texts(r: &Answer) -> Vec<&str> {
    r["entries"].as_array().unwrap().iter().map(|entry| entry["text"].as_str().unwrap()).collect()
}

fn filled(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| !text.is_empty())
}

/// send_message posts the turn body, waits for the new turn and returns its reply
#[rt::test]
async fn posts_the_turn_body_and_returns_its_reply() {
    let h = plain().await;
    let after = snapshot(json!({ "turns": [turn(json!({})), completed(2, 2)],
        "items": [user("hi", json!({ "turnId": "t2" })), assistant("hello!", json!({ "turnId": "t2" }))] }));
    h.thread_after_post(snapshot(json!({})), after, 21);
    let p = send(&h.ctx, json!({ "sessionId": "c1", "text": " hi ", "planMode": false, "wait": true, "timeoutMs": 5_000 }));
    tick().await;
    h.publish(done());
    let r = p.await.unwrap();
    let sent = h.api.calls.borrow().iter().find(|call| call.path == TURN).unwrap().body.clone().unwrap();
    assert_eq!((&sent["input"], &sent["interactionMode"]), (&json!("hi"), &json!("default")));
    assert_eq!((&r["seq"], &r["outcome"], &r["turnId"], &r["reply"]), (&json!(21), &json!("completed"), &json!("t2"), &json!("hello!")));
    assert_eq!(r.get("pending"), None);
}

/// send_message without wait returns sent; attachments are uploaded first and referenced
#[rt::test]
async fn without_wait_returns_sent_attachments_uploaded_first() {
    let h = plain().await;
    h.api.on(DaemonMethod::Post, TURN, accepted(3));
    let args = json!({ "sessionId": "c1", "text": "see", "attachments": png(), "planMode": false, "wait": false, "timeoutMs": 1000 });
    let r = send(&h.ctx, args).await.unwrap();
    assert_eq!(r["outcome"], "sent");
    let sent = h.api.calls.borrow().iter().find(|call| call.path == TURN).unwrap().body.clone().unwrap();
    let ids: Vec<_> = sent["attachments"].as_array().unwrap().iter().map(|attachment| attachment["id"].clone()).collect();
    assert_eq!(ids, ["c1-att-1"]);
    assert_eq!(sent["input"], "see");
}

/// send_message refusals: empty, pending request, plan mode unsupported; an errored session is sent to
#[rt::test]
async fn refusals_and_an_errored_session_is_sent_to() {
    let h = plain().await;
    let ask = |ctx: &ToolContext, over: Value| {
        send(ctx, with(json!({ "sessionId": "c1", "text": "hi", "planMode": false, "wait": false, "timeoutMs": 1000 }), over))
    };
    assert_eq!(refusal(ask(&h.ctx, json!({ "text": "  " }))).await.code, "INVALID_ARGUMENT");
    // An errored session is restarted by the next message, and a stopped one resumes on it.
    for status in ["error", "stopped"] {
        let h = harness(vec![chat(json!({ "chatSessionStatus": status }))], snapshot(json!({}))).await;
        h.api.on(DaemonMethod::Post, TURN, accepted(2));
        assert_eq!(ask(&h.ctx, json!({})).await.unwrap()["outcome"], "sent", "{status}");
    }
    let grok = harness(vec![chat(json!({ "refId": "grok" }))], snapshot(json!({}))).await;
    grok.api.on(DaemonMethod::Get, PROVIDERS, ok(json!({ "hostInstanceId": "h", "providers": [{ "id": "grok", "refIds": ["grok"], "installed": true, "version": "1",
        "status": "ready", "auth": { "status": "unknown" }, "checkedAt": stamp(0), "slashCommands": [], "skills": [], "models": [],
        "capabilities": { "sessionModelSwitch": "in-session", "showPlanModeToggle": false, "reportsContextWindow": true,
            "compaction": { "type": "slash-command", "command": "/compact" } } }] })));
    let e = refusal(ask(&grok.ctx, json!({ "planMode": true }))).await;
    assert_eq!(e.code, "INVALID_ARGUMENT");
    assert!(e.message.to_lowercase().contains("plan mode"), "{}", e.message);
    assert_eq!(h.posts(), 0);
}

/// send_message reports needs-input with the pending requests, and timeout
#[rt::test]
async fn reports_needs_input_and_timeout() {
    let h = plain().await;
    let asked = snapshot(json!({ "turns": [turn(json!({})), completed(2, 2)],
        "items": [assistant("The child still needs approval.", json!({ "turnId": "t2" }))], "pending": command_approval() }));
    h.thread_after_post(snapshot(json!({})), asked, 4);
    let args = |timeout_ms: i64| json!({ "sessionId": "c1", "text": "go", "planMode": false, "wait": true, "timeoutMs": timeout_ms });
    let p = send(&h.ctx, args(5_000));
    tick().await;
    h.publish(chat(json!({ "chatSessionStatus": "running", "hasPendingApprovals": true })));
    let r = p.await.unwrap();
    assert_eq!(r["outcome"], "needs-input");
    assert_eq!(r["pending"]["approvals"][0]["requestId"], "r1");
    assert_eq!(r.get("reply"), None);
    let slow = plain().await;
    slow.api.on(DaemonMethod::Post, TURN, accepted(5));
    assert_eq!(send(&slow.ctx.at(racing()), args(1000)).await.unwrap()["outcome"], "timeout");
}

/// implement_plan sends the prefixed plan in default mode; refuses without an actionable plan
#[rt::test]
async fn implement_plan_sends_the_prefixed_plan() {
    let plan = activity("turn.proposed.completed", json!({ "planId": "p1", "planMarkdown": "  # Plan\n1. do  " }), json!({}));
    let h = harness(vec![chat(json!({ "hasActionableProposedPlan": true }))], snapshot(json!({ "items": [plan] }))).await;
    h.api.on(DaemonMethod::Post, TURN, accepted(6));
    assert_eq!(implement_plan(&h.ctx).await.unwrap()["outcome"], "sent");
    let sent = h.api.calls.borrow().iter().find(|call| call.path == TURN).unwrap().body.clone().unwrap();
    assert_eq!((&sent["input"], &sent["interactionMode"]), (&json!("PLEASE IMPLEMENT THIS PLAN:\n# Plan\n1. do"), &json!("default")));
    let none = plain().await;
    assert_eq!(refusal(implement_plan(&none.ctx)).await.code, "INVALID_ARGUMENT");
}

// --- Beyond the brief: the Task 9 rulings, and the spec points (§7.4, §7.6) its code left out ---

/// implement_plan sends the FULL plan: a plan slimmed on the wire is read back unslimmed, never sent cut
#[rt::test]
async fn implement_plan_reads_a_slimmed_plan_back_whole() {
    let full = format!("# Plan\n{}", ["1. a step long enough to matter"; 700].join("\n")); // ~22 KB: over the 16 KiB wire cap
    let cut = format!("{}…", &full[..1_000]);
    let plan = activity("turn.proposed.completed", json!({ "planId": "p1", "planMarkdown": cut, "truncated": true }), json!({}));
    let item_path = agent_chat_routes::item("c1", plan["id"].as_str().unwrap());
    let planned = async || harness(vec![chat(json!({ "hasActionableProposedPlan": true }))], snapshot(json!({ "items": [plan] }))).await;
    let h = planned().await;
    let whole = with(plan.clone(), json!({ "payload": { "planId": "p1", "planMarkdown": full } }));
    h.api.on(DaemonMethod::Get, &item_path, ok(json!({ "item": whole })));
    h.api.on(DaemonMethod::Post, TURN, accepted(7));
    assert_eq!(implement_plan(&h.ctx).await.unwrap()["outcome"], "sent");
    let sent = h.api.calls.borrow().iter().find(|call| call.path == TURN).unwrap().body.clone().unwrap();
    assert_eq!(sent["input"], format!("PLEASE IMPLEMENT THIS PLAN:\n{full}"));
    // No full copy to be had: refused, rather than having the agent implement a cut plan.
    let gone = planned().await;
    assert_eq!(refusal(implement_plan(&gone.ctx)).await.code, "NOT_FOUND");
    assert_eq!(gone.posts(), 0, "nothing was sent");
}

/// implement_plan judges the plan on the fresh snapshot (the host's rule), not on the summary one poll behind
#[rt::test]
async fn implement_plan_judges_the_fresh_snapshot() {
    let plan = activity("turn.proposed.completed", json!({ "planId": "p1", "planMarkdown": "# Plan" }), json!({}));
    // Already implemented, the summary not caught up yet: a second call must not send the plan twice.
    let implemented = snapshot(json!({ "items": [plan, user("PLEASE IMPLEMENT THIS PLAN:\n# Plan", json!({ "turnId": "t2" }))] }));
    let twice = harness(vec![chat(json!({ "hasActionableProposedPlan": true }))], implemented).await;
    let e = refusal(implement_plan(&twice.ctx)).await;
    assert_eq!(e.code, "INVALID_ARGUMENT");
    assert!(e.message.contains("already"), "{}", e.message);
    assert_eq!(twice.posts(), 0, "nothing was sent");
    // Just proposed: the snapshot has the plan before the summary flags it.
    let fresh = harness(vec![chat(json!({ "hasActionableProposedPlan": false }))], snapshot(json!({ "items": [plan] }))).await;
    fresh.api.on(DaemonMethod::Post, TURN, accepted(8));
    assert_eq!(implement_plan(&fresh.ctx).await.unwrap()["outcome"], "sent");
}

/// send_message: a needs-input the snapshot does not confirm is the summary's lag, and the wait goes on
#[rt::test]
async fn an_unconfirmed_needs_input_is_the_summarys_lag() {
    let h = plain().await;
    let listed = h.listing(chat(json!({})));
    let publish = |s: Value| {
        listed.replace(h.place(s.clone()));
        h.publish(s);
    };
    let after = snapshot(json!({ "turns": [turn(json!({})), completed(2, 2)],
        "items": [user("go on", json!({ "turnId": "t2" })), assistant("done.", json!({ "turnId": "t2" }))] }));
    h.thread_after_post(snapshot(json!({})), after, 30);
    let p = send(&h.ctx, json!({ "sessionId": "c1", "text": "go on", "planMode": false, "wait": true, "timeoutMs": 5_000 }));
    tick().await;
    // One poll behind: the question just answered is still flagged, while the snapshot has no request open.
    publish(stale_question());
    ticks(10).await;
    assert!(h.reads(THREAD) <= 3, "a stale flag must not busy-poll the snapshot");
    assert!(!p.is_settled(), "still waiting");
    publish(done());
    tick().await;
    assert!(p.is_settled(), "the bus event ends the stale wait at once, long before the 2 s re-check");
    let r = p.await.unwrap();
    assert_eq!((&r["outcome"], &r["turnId"], &r["reply"]), (&json!("completed"), &json!("t2"), &json!("done.")));
    assert_eq!(r.get("pending"), None);
    assert_eq!(r.get("session"), None, "the alias answers the reply, not the session detail");
}

/// send_message: a wait on a flag the snapshot never confirms still ends — at the timeout, on a close, on an abort
#[rt::test]
async fn a_wait_on_a_stale_flag_still_ends() {
    let stale = async |timeout_ms: i64, now: Option<NowFn>, signal: Option<AbortSignal>| {
        let h = plain().await;
        // One poll behind from the start (right after answer_question): the list still flags a question the snapshot no longer has.
        h.listing(stale_question());
        h.api.on(DaemonMethod::Post, TURN, accepted(40));
        let ctx = ToolContext { now: now.unwrap_or(h.ctx.now.clone()), signal: signal.unwrap_or(h.ctx.signal.clone()), api: h.api.clone() };
        let run = send(&ctx, json!({ "sessionId": "c1", "text": "go on", "planMode": false, "wait": true, "timeoutMs": timeout_ms }));
        (h, run)
    };
    let (late, late_run) = stale(60_000, Some(racing()), None).await;
    assert_eq!(late_run.await.unwrap()["outcome"], "timeout", "an unconfirmed flag is not an outcome");
    let (gone, gone_run) = stale(5_000, None, None).await;
    tick().await;
    assert!(!gone_run.is_settled(), "parked on the stale flag");
    gone.api.emit(&bus_event("session.closed", json!({ "id": "c1" })));
    tick().await;
    assert!(gone_run.is_settled(), "the close ends the wait at once");
    assert_eq!(refusal(gone_run).await.code, "SESSION_NOT_FOUND");
    let abort = AbortController::new();
    let (dropped, dropped_run) = stale(5_000, None, Some(abort.signal())).await;
    tick().await;
    assert!(!dropped_run.is_settled(), "parked on the stale flag");
    abort.abort();
    tick().await;
    assert!(dropped_run.is_settled(), "the abort ends the wait at once");
    assert_eq!(dropped_run.await.unwrap()["outcome"], "timeout");
    assert_eq!([late, gone, dropped].map(|h| h.api.listener_count()), [0, 0, 0], "every bus listener is removed");
}

/// send_message: PENDING_REQUEST names each open request and respond_to_request, never the removed tools
#[rt::test]
async fn pending_request_names_each_open_request() {
    let open = snapshot(json!({ "pending": { "approvals": [{ "requestId": "r1", "requestKind": "command", "createdAt": stamp(5) }],
        "userInputs": [{ "requestId": "q1", "createdAt": stamp(6), "dismissible": false, "questions": [] }] } }));
    let h = harness(vec![chat(json!({ "hasPendingApprovals": true, "hasPendingUserInput": true }))], open).await;
    let e = refusal(send(&h.ctx, json!({ "sessionId": "c1", "text": "hi", "planMode": false, "wait": false, "timeoutMs": 1000 }))).await;
    assert_eq!(e.code, "PENDING_REQUEST");
    assert_eq!(json::to_value(&e.detail), json!({ "approvals": ["r1"], "questions": ["q1"] }));
    for named in ["r1", "q1", "respond_to_request"] {
        assert!(e.message.contains(named), "{named}: {}", e.message);
    }
    for removed in ["resolve_approval", "answer_question", "dismiss_question"] {
        assert!(!e.message.contains(removed), "{removed}: {}", e.message);
    }
}

/// read_transcript accepts maxChars through 55000 with a 40000-byte default
#[rt::test]
async fn read_transcript_max_chars() {
    let schema = read_transcript_schema();
    assert_eq!(schema.parse(&json!({ "sessionId": "c1" })).unwrap()["maxChars"], 40_000);
    assert!(schema.safe_parse(&json!({ "sessionId": "c1", "maxChars": 55_000 })).is_ok());
    assert!(schema.safe_parse(&json!({ "sessionId": "c1", "maxChars": 55_001 })).is_err());
}

// --- Fix round 1: the baseline is read right before the POST; a reply is this message's only if its turn was not over then ---

/// c1 with t2 running, in the list and in the thread.
async fn running_t2() -> Harness {
    let running = chat(json!({ "chatSessionStatus": "running", "latestTurn": latest("t2", "running", 2, None) }));
    let t2 = json!({ "turnId": "t2", "turnCount": null, "state": "running", "requestedAt": stamp(2), "startedAt": stamp(2), "completedAt": null });
    let snap = snapshot(json!({ "head": head(json!({ "session": { "status": "running", "activeTurnId": "t2" } })), "turns": [turn(json!({})), turn(t2)] }));
    harness(vec![running], snap).await
}

fn old_t2() -> Value {
    assistant("OLD (t2)", json!({ "turnId": "t2" }))
}

/// Uploading ends t2, in the thread and in the list.
fn t2_ends_during_the_upload(h: &Harness) {
    let listed = ok(json!([h.place(done())]));
    let answer = h.thread(snapshot(json!({ "turns": [turn(json!({})), completed(2, 2)], "items": [old_t2()] })));
    h.on_upload(move |api| {
        api.on(DaemonMethod::Get, SESSIONS, listed.clone()).on(DaemonMethod::Get, THREAD, answer.clone());
    });
}

/// t3 answered after t2.
fn t3_answered() -> Value {
    snapshot(json!({ "turns": [turn(json!({})), completed(2, 2), completed(3, 4)], "items": [old_t2(), assistant("NEW (t3)", json!({ "turnId": "t3" }))] }))
}

/// send_message: the baseline is read right before the POST, so a turn that ended during the upload is not this message's
#[rt::test]
async fn the_baseline_is_read_right_before_the_post() {
    let h = running_t2().await;
    // t2 ends while the attachment uploads, and the summary catches up before the POST.
    t2_ends_during_the_upload(&h);
    h.api.on(DaemonMethod::Post, TURN, accepted(60));
    let args = json!({ "sessionId": "c1", "text": "and this", "attachments": png(), "planMode": false, "wait": true, "timeoutMs": 5_000 });
    let p = send(&h.ctx, args);
    tick().await;
    assert_eq!(h.posts(), 1, "parked on the turn, not on the upload");
    assert!(!p.is_settled(), "t2 ending is not this message's outcome");
    h.api.on(DaemonMethod::Get, THREAD, h.thread(t3_answered()));
    h.publish(chat(json!({ "latestTurn": latest("t3", "completed", 4, Some(5)) })));
    let r = p.await.unwrap();
    assert_eq!((&r["outcome"], &r["turnId"], &r["reply"]), (&json!("completed"), &json!("t3"), &json!("NEW (t3)")));
}

/// send_message never returns an earlier turn's id or reply: a provider that fails to (re)start
#[rt::test]
async fn never_returns_an_earlier_turns_reply() {
    let items = json!([user("earlier", json!({})), assistant("OLD REPLY (turn t1)", json!({}))]);
    // "starting" — a stopped session restarting its provider — with t1 long finished (the reviewer's reproduction).
    let h = harness(vec![chat(json!({ "chatSessionStatus": "starting" }))], snapshot(json!({ "items": items }))).await;
    // A send with wait:false just before: its turn is still a pending row with no id, so the summary never names t1.
    let row = |state: &str, completed: Option<i64>| json!({ "turnId": null, "state": state, "startedAt": null, "completedAt": completed.map(stamp) });
    let pending = turn(json!({ "turnId": null, "state": "pending", "turnCount": null, "requestedAt": stamp(2), "startedAt": null, "completedAt": null }));
    let queued = chat(json!({ "chatSessionStatus": "running", "latestTurn": row("pending", None) }));
    let q = harness(vec![queued], snapshot(json!({ "items": items, "turns": [turn(json!({})), pending] }))).await;
    let failures = [(h, "hi", json!({ "chatSessionStatus": "error" })), (q, "and hi", json!({ "chatSessionStatus": "error", "latestTurn": row("failed", Some(3)) }))];
    for (h, text, failed) in failures {
        h.api.on(DaemonMethod::Post, TURN, accepted(61));
        let p = send(&h.ctx, json!({ "sessionId": "c1", "text": text, "planMode": false, "wait": true, "timeoutMs": 5_000 }));
        tick().await;
        h.publish(chat(failed));
        let r = p.await.unwrap();
        assert_eq!(r["outcome"], "failed", "{text}");
        assert_eq!((r.get("turnId"), r.get("reply")), (None, None), "{text}");
    }
}

/// send_message refusals upload nothing; plan mode needs a known capability
#[rt::test]
async fn refusals_upload_nothing() {
    let ask = |ctx: &ToolContext, plan_mode: bool| {
        send(ctx, json!({ "sessionId": "c1", "text": "hi", "attachments": png(), "planMode": plan_mode, "wait": false, "timeoutMs": 1000 }))
    };
    let pending = harness(vec![chat(json!({ "hasPendingApprovals": true }))], snapshot(json!({ "pending": command_approval() }))).await;
    assert_eq!(refusal(ask(&pending.ctx, false)).await.code, "PENDING_REQUEST");
    // The provider list could not be read: get_session reports supports.planMode false, and the gate agrees.
    let blind = plain().await;
    let down = json!({ "error": { "code": "HOST_UNAVAILABLE", "message": "The agent host is restarting." } });
    blind.api.on(DaemonMethod::Get, PROVIDERS, reply(503, down));
    let e = refusal(ask(&blind.ctx, true)).await;
    assert_eq!(e.code, "INVALID_ARGUMENT");
    assert!(e.message.to_lowercase().contains("plan mode"), "{}", e.message);
    for h in [pending, blind] {
        assert_eq!(h.api.uploads.borrow().len(), 0, "nothing was uploaded");
        assert_eq!(h.posts(), 0, "nothing was posted");
    }
}

// --- Final wave C1: the timed stale re-check, the summary half of "over", a stamped running turn, a lagging list ---

/// send_message: with no bus event at all, a stale needs-input is rechecked and the completed reply returned
#[rt::test(paused)]
async fn a_stale_needs_input_is_rechecked_by_time() {
    let h = plain().await;
    // One poll behind from the start: the list flags a question the snapshot no longer has.
    let listed = h.listing(stale_question());
    let host_settled = Rc::new(Cell::new(false));
    let after = snapshot(json!({ "turns": [turn(json!({})), completed(2, 2)], "items": [assistant("done.", json!({ "turnId": "t2" }))] }));
    h.thread_when(&host_settled, snapshot(json!({})), after);
    h.api.on(DaemonMethod::Post, TURN, accepted(70));
    let (clock, now) = clock();
    let p = send(&h.ctx.at(now), json!({ "sessionId": "c1", "text": "go on", "planMode": false, "wait": true, "timeoutMs": 60_000 }));
    ticks(10).await;
    // t2 settles, but the event that says so is lost: only the timed re-check can notice.
    listed.replace(h.place(done()));
    host_settled.set(true);
    clock.set(clock.get() + 2_000);
    time::advance(2_000).await;
    ticks(10).await;
    assert!(p.is_settled(), "the 2 s re-check read the list again and saw t2 settled");
    let r = p.await.unwrap();
    assert_eq!((&r["outcome"], &r["turnId"], &r["reply"]), (&json!("completed"), &json!("t2"), &json!("done.")));
}

/// send_message: a stale park never outlives the timeout — the last one is only what is left of it
#[rt::test(paused)]
async fn a_stale_park_never_outlives_the_timeout() {
    let h = plain().await;
    h.listing(stale_question());
    h.api.on(DaemonMethod::Post, TURN, accepted(71));
    let (clock, now) = clock();
    let elapse = async |ms: u64| {
        clock.set(clock.get() + ms as i64);
        time::advance(ms).await;
        ticks(10).await;
    };
    let p = send(&h.ctx.at(now), json!({ "sessionId": "c1", "text": "go on", "planMode": false, "wait": true, "timeoutMs": 3_000 }));
    ticks(10).await;
    elapse(2_000).await; // the first re-check: still stale, 1 000 ms left
    elapse(999).await;
    assert!(!p.is_settled(), "the second park is the 1 000 ms that are left, not another 2 s");
    elapse(1).await;
    assert!(p.is_settled(), "over at the timeout");
    assert_eq!(p.await.unwrap()["outcome"], "timeout");
}

/// send_message: a turn that ended during the upload is over even when only the summary knows it — a failed next turn returns no old reply
#[rt::test]
async fn a_turn_only_the_summary_knows_is_over() {
    // The snapshot the send is checked on still shows t2 running: only the summary read right before the POST says it ended.
    let h = running_t2().await;
    t2_ends_during_the_upload(&h);
    h.api.on(DaemonMethod::Post, TURN, accepted(72));
    let args = json!({ "sessionId": "c1", "text": "and this", "attachments": png(), "planMode": false, "wait": true, "timeoutMs": 5_000 });
    let p = send(&h.ctx, args);
    tick().await;
    // The next turn's provider fails to start: the session errors with t2 still its latest turn.
    h.publish(chat(json!({ "chatSessionStatus": "error", "latestTurn": latest("t2", "completed", 2, Some(3)) })));
    let r = p.await.unwrap();
    assert_eq!(r["outcome"], "failed");
    assert_eq!(r.get("reply"), None, "t2's reply answers an earlier message");
    assert_eq!(r.get("turnId"), None);
}

/// send_message: a running turn stamped with a mid-turn completedAt is not over — a steer into it gets its reply
#[rt::test]
async fn a_stamped_running_turn_is_not_over() {
    // turn_state.rs: a running turn's completedAt can hold a mid-turn placeholder-checkpoint stamp; only the state settles a turn.
    let running = chat(json!({ "chatSessionStatus": "running", "latestTurn": latest("t2", "running", 2, Some(3)) }));
    let t2 = json!({ "turnId": "t2", "turnCount": null, "state": "running", "requestedAt": stamp(2), "startedAt": stamp(2), "completedAt": stamp(3) });
    let old = assistant("OLD (t1)", json!({}));
    let live = snapshot(json!({ "head": head(json!({ "session": { "status": "running", "activeTurnId": "t2" } })),
        "turns": [turn(json!({})), turn(t2)], "items": [old] }));
    let h = harness(vec![running], live.clone()).await;
    let t2 = json!({ "turnId": "t2", "turnCount": 2, "requestedAt": stamp(2), "startedAt": stamp(2), "completedAt": stamp(5) });
    let answered = snapshot(json!({ "turns": [turn(json!({})), turn(t2)], "items": [old, assistant("steered answer", json!({ "turnId": "t2" }))] }));
    let settled = Rc::new(Cell::new(false));
    h.thread_when(&settled, live, answered);
    h.api.on(DaemonMethod::Post, TURN, accepted(73));
    let args = |wait: bool| json!({ "sessionId": "c1", "text": "also the edge case", "planMode": false, "wait": wait, "timeoutMs": 5_000 });
    assert_eq!(send(&h.ctx, args(false)).await.unwrap()["turnId"], "t2", "wait:false names the steered turn");
    let p = send(&h.ctx, args(true));
    tick().await;
    settled.set(true);
    h.publish(chat(json!({ "latestTurn": latest("t2", "completed", 2, Some(5)) })));
    let r = p.await.unwrap();
    assert_eq!((&r["outcome"], &r["turnId"], &r["reply"]), (&json!("completed"), &json!("t2"), &json!("steered answer")));
}

/// send_message: the list catching up on a turn that was already over is not this message's outcome — the wait goes on to its own turn
#[rt::test]
async fn the_list_catching_up_is_not_this_messages_outcome() {
    let h = plain().await;
    // The host has settled t2 (the snapshot says so) while the list, one poll behind, still shows it running.
    let listed = h.listing(chat(json!({ "chatSessionStatus": "running", "latestTurn": latest("t2", "running", 2, None) })));
    let publish = |s: Value| {
        listed.replace(h.place(s.clone()));
        h.publish(s);
    };
    h.api.on(DaemonMethod::Get, THREAD, h.thread(snapshot(json!({ "turns": [turn(json!({})), completed(2, 2)], "items": [old_t2()] }))));
    h.api.on(DaemonMethod::Post, TURN, accepted(74));
    let p = send(&h.ctx, json!({ "sessionId": "c1", "text": "next", "planMode": false, "wait": true, "timeoutMs": 5_000 }));
    tick().await;
    publish(done());
    ticks(10).await;
    assert!(!p.is_settled(), "t2 settling in the list is old news");
    h.api.on(DaemonMethod::Get, THREAD, h.thread(t3_answered()));
    publish(chat(json!({ "latestTurn": latest("t3", "completed", 4, Some(5)) })));
    let r = p.await.unwrap();
    assert_eq!((&r["outcome"], &r["turnId"], &r["reply"]), (&json!("completed"), &json!("t3"), &json!("NEW (t3)")));
}

/// read_transcript includes its truncation hint within the byte budget when only the roster is trimmed
#[rt::test]
async fn read_transcript_hint_within_the_budget() {
    // Rows without most of the contract's fields, as an older host's may be.
    let row = |i: i64| {
        json!({ "id": format!("task-{i}"), "kind": "subagent", "agentKind": "agent",
            "title": format!("Survey package {i}: list its exports, callers and test coverage"), "status": "completed", "firstSeenAt": stamp(i) })
    };
    let items = json!([user("Survey the packages.", json!({})), assistant("Every package is surveyed.", json!({}))]);
    let h = harness(vec![chat(json!({}))], snapshot(json!({ "items": items, "roster": (0..40).map(row).collect::<Vec<_>>() }))).await;
    let r = read_transcript(&h.ctx, json!({ "maxChars": 2_000 })).await.unwrap();
    assert_eq!(texts(&r), ["Survey the packages.", "Every package is surveyed."]);
    assert_eq!((&r["truncated"], &r["subagentsTruncated"]), (&json!(true), &json!(true)));
    assert!(filled(r.get("hint")));
    assert!(result_bytes(&r) <= 2_000);
}

/// send_message planMode on a degraded 200 providers body: the capability could not be read, and the refusal says so
#[rt::test]
async fn plan_mode_on_a_degraded_providers_body() {
    let ask = |ctx: &ToolContext| send(ctx, json!({ "sessionId": "c1", "text": "plan it", "planMode": true, "wait": false, "timeoutMs": 1000 }));
    let supported = plain().await;
    supported.api.on(DaemonMethod::Post, TURN, accepted(1));
    assert_eq!(ask(&supported.ctx).await.unwrap()["outcome"], "sent");
    let claude = |capabilities: Value| json!({ "id": "claude", "refIds": ["claude"], "installed": true, "version": "2", "status": "ready",
        "auth": { "status": "authenticated" }, "checkedAt": stamp(0), "slashCommands": [], "skills": [], "models": [], "capabilities": capabilities });
    // An older host's degraded rows: capabilities a string, or null; a null row beside it; a body with no list at all.
    for providers in [json!([claude(json!("plan"))]), json!([null, claude(json!(null))]), json!("claude")] {
        let h = plain().await;
        h.api.on(DaemonMethod::Get, PROVIDERS, ok(json!({ "hostInstanceId": "h", "providers": providers })));
        assert_eq!(refusal(ask(&h.ctx)).await.code, "INVALID_ARGUMENT", "{providers}");
        assert_eq!(h.posts(), 0, "nothing was posted");
    }
}

// --- Final fix wave F2 ---

/// read_transcript refuses an empty agentId rather than answering the main view
#[rt::test]
async fn read_transcript_refuses_an_empty_agent_id() {
    let schema = read_transcript_schema();
    assert!(schema.safe_parse(&json!({ "sessionId": "c1", "agentId": "" })).is_err());
    assert!(schema.safe_parse(&json!({ "sessionId": "c1", "agentId": "task-1" })).is_ok());
}

/// send_message's result keeps within the cap beside a full detail: the pending request it returns twice is paid for by the subagent list
#[rt::test]
async fn the_result_keeps_within_the_cap_beside_a_full_detail() {
    // A roster row as the host folds it, with a long title, progress and error.
    let row = |i: i64| {
        let text = |label: &str| format!("{label} of agent {i}: {}", "a long line of narration ".repeat(60));
        json!({ "id": format!("task-{i}"), "kind": "subagent", "agentKind": "agent", "title": text("Title"), "role": null, "model": "sonnet", "effort": "high",
            "status": "completed", "activationCount": 1, "usage": null, "progress": text("Progress"), "lastToolName": "Read", "result": null, "error": text("Error"),
            "outputFile": null, "exitCode": null, "isBackgrounded": false, "parentAgentId": null, "agentIndex": null, "phaseIndex": null, "phaseTitle": null,
            "attempt": 1, "workflowName": null, "phases": [], "runHandles": null, "recentActivity": [], "firstSeenAt": stamp(i), "startedAt": stamp(i),
            "completedAt": stamp(i + 1), "updatedAt": stamp(i + 1) })
    };
    let answer = str16::slice(&format!("Done. {}", "the reply goes on ".repeat(1_000)), 0, 16_000).to_string();
    let command = format!("rm -rf {}", "build/".repeat(600)); // 3 607 characters: whole, under the view's 4 096 cap
    let items = vec![user("go", json!({ "turnId": "t1" })), assistant(&answer, json!({ "turnId": "t1" }))];
    let before = snapshot(json!({ "items": items, "roster": (0..100).map(row).collect::<Vec<_>>() }));
    // Right after the post, the agent asks to run a long command.
    let payload = json!({ "requestId": "r1", "requestKind": "command", "detail": command, "args": { "toolName": "Bash", "input": { "command": command } } });
    let asking = activity("approval.requested", payload, json!({ "tone": "approval" }));
    let approval = json!({ "requestId": "r1", "requestKind": "command", "createdAt": stamp(5), "detail": command });
    let after_items = [items, vec![asking]].concat();
    let after = with(before.clone(), json!({ "items": after_items, "pending": { "approvals": [approval], "userInputs": [] } }));
    let h = harness(vec![chat(json!({}))], before.clone()).await;
    h.thread_after_post(before, after, 11);
    let r = send(&h.ctx, json!({ "sessionId": "c1", "text": "go on", "planMode": false, "wait": false, "timeoutMs": 1000 })).await.unwrap();
    let session = &r["session"];
    assert_eq!(r["outcome"], "sent");
    assert!(result_bytes(&r) <= 60_000, "{} bytes", result_bytes(&r));
    assert_eq!(r["pending"], session["pending"], "the request, whole, in both places");
    assert_eq!(session["pending"]["approvals"][0]["detail"], command);
    assert_eq!(session["lastReply"]["text"], answer, "the reply stays whole");
    assert_eq!(session["subagentsTruncated"], true);
}

/// send_message: a reply too wide for one result beside a wide plan is cut by bytes, on a code-point boundary, and comes back as `reply`
/// with replyTruncated — the plan kept whole
#[rt::test]
async fn a_reply_too_wide_is_cut_by_bytes() {
    let plan = "漢".repeat(16_384); // 49 152 bytes of UTF-8
    let answer = "😀".repeat(16_384); // 65 536 bytes
    let after = snapshot(json!({ "turns": [turn(json!({})), completed(2, 2)], "items": [
        user("plan it", json!({ "turnId": "t2" })),
        assistant(&answer, json!({ "turnId": "t2" })),
        activity("turn.proposed.completed", json!({ "planId": "p1", "planMarkdown": plan }), json!({ "turnId": "t2" }))
    ] }));
    // The send, its turn settling with that reply and plan, through `start`.
    let scenario = async |start: fn(&ToolContext) -> Promise<Result<Answer>>| {
        let h = plain().await;
        let posted = h.thread_after_post(snapshot(json!({})), after.clone(), 30);
        // The barrier: the turn wait's own bus subscription, the first one after the post (never a sleep).
        let watching = Deferred::new();
        let (api, resolve) = (Rc::downgrade(&h.api), watching.clone());
        h.api.overrides.borrow_mut().subscribe = Some(Rc::new(move |listener| {
            let off = api.upgrade().unwrap().default_subscribe(listener);
            if posted.get() {
                resolve.resolve(());
            }
            off
        }));
        let p = start(&h.ctx);
        watching.promise().await;
        h.publish(done());
        let r = p.await.unwrap();
        assert_eq!((&r["outcome"], &r["turnId"], &r["replyTruncated"]), (&json!("completed"), &json!("t2"), &json!(true)));
        assert!(result_bytes(&r) <= 60_000, "{} bytes", result_bytes(&r));
        let text = r["reply"].as_str().unwrap();
        assert!(!text.is_empty() && text.len() < answer.len() && answer.starts_with(text), "a head of the reply, whole code points");
        r
    };
    // An external `reply: "wait"` answers the session detail beside the reply (`send_result`'s fit): the reply went first, and cutting
    // it made room for the whole plan.
    let external = scenario(|ctx| {
        run(send_message_tool(), json!({ "sessionId": "c1", "text": "go", "reply": "wait", "timeoutSeconds": 5 }), ctx.external())
    });
    let external = external.await;
    let session = &external["session"];
    assert_eq!(session.get("lastReply"), None, "returned once, as reply");
    assert!(session["plan"]["markdown"] == plan && session["plan"]["truncated"] == false, "the reply went first, and cutting it made room");
    // The old host's `thread_send {wait}` alias: the same cut reply, without the detail.
    let alias = scenario(|ctx| send(ctx, json!({ "sessionId": "c1", "text": "go", "planMode": false, "wait": true, "timeoutMs": 5_000 }))).await;
    assert_eq!(alias.get("session"), None, "the alias answers the reply, not the session detail");
}

// --- Older history (design item 3): read_transcript pages the host's thread index ---

/// A thread of `n` started turns (each an opening message written with the idle session's null turnId and linked back by
/// `userMessageId`, then a reply) whose retained window holds turns `oldest`..n, with the bounds a current host stamps; and the rows of
/// any turns, for a page to answer with.
struct History {
    turns: Vec<Value>,
    rows: Vec<[Value; 2]>,
    snap: Value,
}

fn history(n: usize, oldest: usize) -> History {
    let (mut turns, mut rows) = (vec![], vec![]);
    for t in 1..=n {
        let ask = user(&format!("ask {t}"), json!({ "turnId": null, "id": format!("ask-{t}") }));
        let answer = assistant(&format!("reply {t}"), json!({ "turnId": format!("t{t}"), "id": format!("reply-{t}") }));
        turns.push(turn(json!({ "turnId": format!("t{t}"), "turnCount": t, "requestedAt": ask["createdAt"], "startedAt": ask["createdAt"],
            "completedAt": answer["createdAt"], "userMessageId": ask["id"] })));
        rows.push([ask, answer]);
    }
    let bounds = json!({ "indexed": true, "hasOlder": true, "beforeCursor": "window", "oldestRetainedOrdinal": oldest, "totalTurns": n });
    let items = rows.get(oldest - 1..).unwrap_or_default().concat();
    let snap = snapshot(json!({ "turns": turns, "items": items, "history": bounds }));
    History { turns, rows, snap }
}

impl History {
    fn rows_of(&self, from: usize, to: usize) -> Vec<Value> {
        self.rows[from - 1..to].concat()
    }

    /// The cursor a host mints for a page that begins inside turn `k`.
    fn cursor_in(&self, k: usize) -> String {
        encode_history_cursor(&HistoryCursor {
            thread_id: "c1".into(),
            before_anchor_at: self.turns[k - 1]["requestedAt"].as_str().unwrap().into(),
            before_turn_id: format!("t{k}"),
            before_seq: Some(k as i64 * 10),
        })
    }
}

/// read_transcript: beforeTurn past turnCount + 1 is refused naming the range, one below 2 by the schema — before any page is read
#[rt::test]
async fn before_turn_out_of_range_is_refused() {
    let schema = read_transcript_schema();
    for before_turn in [json!(1), json!(0), json!(-3), json!(2.5)] {
        assert!(schema.safe_parse(&json!({ "sessionId": "c1", "beforeTurn": before_turn })).is_err(), "beforeTurn {before_turn}");
    }
    assert!(schema.safe_parse(&json!({ "sessionId": "c1", "beforeTurn": 2 })).is_ok());
    let refused = async |n: usize, before_turn: i64| {
        let h = harness(vec![chat(json!({}))], history(n, 1).snap).await;
        let e = refusal(read_transcript(&h.ctx, json!({ "beforeTurn": before_turn }))).await;
        assert_eq!(e.code, "INVALID_ARGUMENT");
        assert_eq!(h.reads(&agent_chat_routes::history("c1")), 0);
        e.message
    };
    let range = refused(10, 12).await;
    assert!(rt::re!(r"\b2\b.*\b11\b").test(&range), "{range}");
    let range = refused(1, 3).await;
    assert!(rt::re!(r"\b2\b").test(&range), "{range}");
    assert!(!refused(0, 2).await.is_empty());
    // turnCount + 1 is the latest turns, as without it.
    let h = harness(vec![chat(json!({}))], history(10, 1).snap).await;
    let r = read_transcript(&h.ctx, json!({ "beforeTurn": 11, "turns": 2 })).await.unwrap();
    assert_eq!((&r["olderTurns"], &r["coveredTurns"]), (&json!(8), &json!([9, 10])));
}

/// read_transcript: with turns named unavailable, the answer — its hint, and the shed hint after it — still fits maxChars
#[rt::test]
async fn unavailable_turns_still_fit_max_chars() {
    let th = history(10, 8);
    let items = [th.rows_of(8, 10), vec![assistant(&"z".repeat(12_000), json!({ "turnId": "t10" }))]].concat();
    let h = harness(vec![chat(json!({}))], with(th.snap, json!({ "items": items }))).await;
    let rebuilding = json!({ "error": { "code": "INDEX_UNAVAILABLE", "message": "rebuilding" } });
    h.api.on(DaemonMethod::Get, &agent_chat_routes::history("c1"), reply(503, rebuilding));
    for max_chars in [2_000, 3_000, 5_000, 9_000, 12_300, 20_000] {
        let r = read_transcript(&h.ctx, json!({ "turns": 5, "maxChars": max_chars })).await.unwrap();
        let bytes = result_bytes(&r);
        assert!(bytes <= max_chars, "maxChars {max_chars}: {bytes} bytes, hint included");
        assert_eq!(r["unavailableTurns"], json!([6, 8]), "maxChars {max_chars}");
        assert!(filled(r.get("hint")), "maxChars {max_chars}: unavailable range is explained");
    }
}

/// read_transcript: a subagent of an older turn is known by the rows a page brought back
#[rt::test]
async fn a_subagent_of_an_older_turn_is_known_by_its_page() {
    let th = history(10, 8);
    let h = harness(vec![chat(json!({}))], th.snap.clone()).await;
    let at = date::iso(date::parse_ms(th.rows[5][1]["createdAt"].as_str().unwrap()).unwrap() + 500);
    let own = assistant("the old agent's own words", json!({ "turnId": "t6", "agentId": "task-old", "createdAt": at, "updatedAt": at }));
    let items = [th.rows_of(5, 6), vec![own], th.rows_of(7, 7)].concat();
    let page = json!({ "threadId": "c1", "turns": [], "items": items, "checkpoints": [], "page": { "beforeCursor": th.cursor_in(5) }, "seq": 999 });
    h.api.on(DaemonMethod::Get, &agent_chat_routes::history("c1"), ok(page));
    let r = read_transcript(&h.ctx, json!({ "turns": 5, "agentId": "task-old" })).await.unwrap();
    assert_eq!(texts(&r), ["the old agent's own words"]);
    // Unknown anywhere, it is still refused.
    assert_eq!(refusal(read_transcript(&h.ctx, json!({ "turns": 5, "agentId": "task-none" }))).await.code, "INVALID_ARGUMENT");
}

/// read_transcript: a workflow member's id, ":wf:" and all, drills into its own rows and is validated like any other
#[rt::test]
async fn a_workflow_members_id_drills_into_its_rows() {
    let member = format!("{WF}:wf:2");
    let snap = snapshot(json!({ "roster": json::to_value(&workflow_roster()), "items": [
        user("audit", json!({ "turnId": "t1" })),
        assistant("The capture did not load.", json!({ "turnId": "t1", "agentId": member })),
        assistant("Underway.", json!({ "turnId": "t1" }))
    ] }));
    let h = harness(vec![chat(json!({}))], snap).await;
    let r = read_transcript(&h.ctx, json!({ "agentId": member })).await.unwrap();
    assert_eq!(texts(&r), ["The capture did not load."]);
    assert_eq!(r["entries"][0]["agentId"], member);
    assert_eq!(refusal(read_transcript(&h.ctx, json!({ "agentId": format!("{WF}:wf:9") }))).await.code, "INVALID_ARGUMENT");
}

// --- Goals §5.1: a `/goal` the host runs itself (Codex) starts no turn and answers in a row ---

const STATUS_ANSWER: &str = "Goal: Ship the parser (active, 2 rounds)";

fn goal_status_row() -> Value {
    activity("goal.status", json!({}), json!({ "summary": STATUS_ANSWER }))
}

/// A `goal.updated` row.
fn goal_updated(goal: Value, change: &str, over: Value) -> Value {
    activity("goal.updated", json!({ "goal": goal, "change": change }), over)
}

/// A Codex tab whose thread reads `before` until a turn is posted, then `after(input)`; the cell records every POST's body.
async fn goal_harness(before: Value, after: impl Fn(&str) -> Value + 'static, over: Value) -> (Harness, Rc<RefCell<Vec<Value>>>) {
    let h = harness(vec![chat(with(json!({ "refId": "codex", "title": "Codex" }), over))], before.clone()).await;
    let (mut registry, mut providers) = (registry(), providers());
    registry["agents"].as_array_mut().unwrap().push(json!({ "id": "codex", "kind": "agent", "name": "Codex", "bin": ["codex"], "enabled": true,
        "installState": "idle", "chat": { "adapter": "codex" } }));
    providers["providers"].as_array_mut().unwrap().push(json!({ "id": "codex", "refIds": ["codex"], "installed": true, "version": "0.155.1", "status": "ready",
        "auth": { "status": "authenticated" }, "checkedAt": stamp(0), "slashCommands": [], "skills": [], "models": [],
        "capabilities": { "sessionModelSwitch": "in-session", "supportsConversationRollback": true, "showPlanModeToggle": true, "reportsContextWindow": true,
            "compaction": { "type": "native" }, "goals": { "command": "host", "actions": ["pause", "resume", "clear"], "continuesAcrossTurns": true } } }));
    h.api.on(DaemonMethod::Get, "/api/registry", ok(registry)).on(DaemonMethod::Get, PROVIDERS, ok(providers));
    let bodies = Rc::new(RefCell::new(Vec::new()));
    let (post, posted) = (bodies.clone(), bodies.clone());
    h.api.on_fn(DaemonMethod::Post, TURN, move |call| {
        post.borrow_mut().push(call.body.clone().unwrap());
        Ok(accepted(30))
    });
    let project_path = h.project_path.clone();
    h.api.on_fn(DaemonMethod::Get, THREAD, move |_| {
        let input = posted.borrow().last().map(|body: &Value| body["input"].as_str().unwrap().to_owned());
        let snap = input.map_or_else(|| before.clone(), |input| after(&input));
        let head = with(&snap["head"], json!({ "adapter": "codex", "refId": "codex" }));
        Ok(thread(&project_path, with(snap, json!({ "head": head }))))
    });
    (h, bodies)
}

fn codex(over: Value) -> Value {
    chat(with(json!({ "refId": "codex" }), over))
}

fn goal_args(text: &str) -> Value {
    json!({ "sessionId": "c1", "text": text, "planMode": false, "wait": true, "timeoutMs": 120_000 })
}

fn unwaited(text: &str) -> Value {
    json!({ "sessionId": "c1", "text": text, "planMode": false, "wait": false, "timeoutMs": 1_000 })
}

/// goals §5.1: a Codex /goal status runs on the host — no turn wait, and the status row is the answer
#[rt::test]
async fn goal_status_runs_on_the_host() {
    let (h, bodies) = goal_harness(snapshot(json!({})), |input| snapshot(json!({ "items": [user(input, json!({})), goal_status_row()] })), json!({})).await;
    let r = goal(&h.ctx, goal_args("  /goal status ")).await.unwrap();
    let sent: Vec<_> = bodies.borrow().iter().map(|body| (body["input"].clone(), body["interactionMode"].clone())).collect();
    assert_eq!(sent, [(json!("/goal status"), json!("default"))]);
    assert_eq!((&r["outcome"], &r["answer"], &r["seq"]), (&json!("goal"), &json!(STATUS_ANSWER), &json!(30)));
    assert_eq!(r.get("turnId"), None, "no turn started, and no agent read the message");
    assert_eq!(r.get("reply"), None);
}

/// goals §5.1: a goal update answers /goal <objective>, with the rest of the same command
#[rt::test]
async fn a_goal_update_answers_with_its_siblings() {
    let previous = json!({ "objective": "Old goal", "status": "active" });
    let cleared = activity("goal.updated", json!({ "goal": null, "change": "cleared", "previous": previous }), json!({ "summary": "Goal cleared: Old goal" }));
    let set = goal_updated(json!({ "objective": "Ship it", "status": "active" }), "set", json!({ "summary": "Goal set: Ship it" }));
    let both = Rc::new(Cell::new(false));
    let landed = both.clone();
    let after = move |input: &str| {
        let mut items = vec![user(input, json!({})), cleared.clone()];
        if landed.get() {
            items.push(set.clone());
        }
        snapshot(json!({ "items": items }))
    };
    let (h, _) = goal_harness(snapshot(json!({})), after, json!({})).await;
    let (clock, now) = clock();
    let p = goal(&h.ctx.at(now), goal_args("/goal Ship it"));
    ticks(10).await;
    assert!(!p.is_settled(), "an update alone waits for its siblings");
    // Replacing a goal writes "cleared", then "set": the second lands inside the settle window.
    both.set(true);
    clock.set(clock.get() + 600);
    h.publish(codex(json!({})));
    let r = p.await.unwrap();
    assert_eq!((&r["outcome"], &r["answer"]), (&json!("goal"), &json!("Goal cleared: Old goal\nGoal set: Ship it")));
}

/// goals §5.1: a failed goal command is outcome failed, and the answer says why
#[rt::test]
async fn a_failed_goal_command_says_why() {
    let failed = activity("goal.command.failed", json!({ "detail": "codex: thread/goal/set timed out" }), json!({ "summary": "Goal command failed", "tone": "error" }));
    let (h, _) = goal_harness(snapshot(json!({})), move |input| snapshot(json!({ "items": [user(input, json!({})), failed] })), json!({})).await;
    let r = goal(&h.ctx, goal_args("/goal pause")).await.unwrap();
    assert_eq!((&r["outcome"], &r["answer"]), (&json!("failed"), &json!("Goal command failed: codex: thread/goal/set timed out")));
}

/// goals §5.1: only rows after the command's own message answer it, and a hidden progress tick never does
#[rt::test]
async fn only_rows_after_the_commands_message_answer_it() {
    // An update that landed between the check and the post answers another command (or none).
    let achieved = goal_updated(json!({ "objective": "Old", "status": "complete" }), "achieved", json!({ "summary": "Goal achieved: Old" }));
    let progress = goal_updated(json!({ "objective": "Ship it", "status": "active" }), "progress", json!({ "id": "goal-progress:c1", "summary": "Goal progress" }));
    let after = move |input: &str| snapshot(json!({ "items": [achieved, user(input, json!({})), progress, goal_status_row()] }));
    let (h, _) = goal_harness(snapshot(json!({})), after, json!({})).await;
    let r = goal(&h.ctx, goal_args("/goal")).await.unwrap();
    assert_eq!((&r["outcome"], &r["answer"]), (&json!("goal"), &json!(STATUS_ANSWER)));
}

/// goals §5.1: a command that writes no row comes back without an answer once the wait runs out
#[rt::test]
async fn a_command_with_no_row_has_no_answer() {
    // Pausing a paused goal changes nothing, so nothing is written: the goal as it stands is in session.chat.
    let (h, bodies) = goal_harness(snapshot(json!({})), |input| snapshot(json!({ "items": [user(input, json!({}))] })), json!({})).await;
    let r = goal(&h.ctx.at(racing()), goal_args("/goal pause")).await.unwrap();
    assert_eq!(r["outcome"], "goal");
    assert_eq!(r.get("answer"), None);
    assert!(filled(r.get("hint")));
    assert_eq!(bodies.borrow().len(), 1);
}

/// goals §5.1: wait:false posts a host /goal and returns sent, as for any message
#[rt::test]
async fn an_unwaited_goal_is_sent() {
    let (h, bodies) = goal_harness(snapshot(json!({})), |input| snapshot(json!({ "items": [user(input, json!({})), goal_status_row()] })), json!({})).await;
    let r = goal(&h.ctx, unwaited("/goal clear")).await.unwrap();
    assert_eq!(r["outcome"], "sent");
    assert_eq!(r.get("answer"), None);
    assert_eq!(bodies.borrow().len(), 1);
}

/// goals §5.1: an open request holds back every message but a /goal the host runs
#[rt::test]
async fn an_open_request_holds_back_all_but_a_host_goal() {
    let asked = snapshot(json!({ "pending": command_approval() }));
    let before = asked.clone();
    let after = move |input: &str| {
        let paused = goal_updated(json!({ "objective": "Ship it", "status": "paused" }), "paused", json!({ "summary": "Goal paused" }));
        with(&before, json!({ "items": [user(input, json!({})), paused] }))
    };
    let (h, bodies) = goal_harness(asked.clone(), after, json!({ "hasPendingApprovals": true, "chatSessionStatus": "running" })).await;
    let r = goal(&h.ctx.at(racing()), goal_args("/goal pause")).await.unwrap();
    assert_eq!((&r["outcome"], &r["answer"]), (&json!("goal"), &json!("Goal paused")));
    assert_eq!(r["pending"]["approvals"][0]["requestId"], "r1", "the request is still open, and reported");
    // A prompt still waits for the card, on the same tab.
    assert_eq!(refusal(goal(&h.ctx, unwaited("hi"))).await.code, "PENDING_REQUEST");
    assert_eq!(bodies.borrow().len(), 1);
    // Where the provider parses /goal (Claude), it is a prompt like any other.
    let claude = harness(vec![chat(json!({ "hasPendingApprovals": true }))], asked).await;
    assert_eq!(refusal(goal(&claude.ctx, unwaited("/goal Ship it"))).await.code, "PENDING_REQUEST");
}

/// goals §5.1: a /goal whose route cannot be told — the capabilities unread — is refused, as plan mode is
#[rt::test]
async fn a_goal_with_no_known_route_is_refused() {
    // Sent as a prompt, the host might run it as a command while the call waited on a turn that never starts.
    let (h, bodies) = goal_harness(snapshot(json!({})), |_| snapshot(json!({})), json!({})).await;
    h.api.on(DaemonMethod::Get, PROVIDERS, reply(503, json!({ "code": "HOST_UNAVAILABLE", "message": "down" })));
    assert_eq!(refusal(goal(&h.ctx, unwaited("/goal pause"))).await.code, "INVALID_ARGUMENT");
    assert_eq!(bodies.borrow().len(), 0, "nothing was sent");
    // Any other text is unaffected: it needs no route.
    assert_eq!(goal(&h.ctx, unwaited("hi")).await.unwrap()["outcome"], "sent");
}

/// goals §5.1: a host /goal with attachments is refused before anything is uploaded or posted
#[rt::test]
async fn a_host_goal_takes_no_attachments() {
    let (h, bodies) = goal_harness(snapshot(json!({})), |_| snapshot(json!({})), json!({})).await;
    let args = with(unwaited("/goal Ship it"), json!({ "attachments": png() }));
    assert_eq!(refusal(goal(&h.ctx, args)).await.code, "INVALID_ARGUMENT");
    assert_eq!(h.api.uploads.borrow().len(), 0);
    assert_eq!(bodies.borrow().len(), 0);
}

/// goals §5.1: on Claude a /goal is an ordinary prompt, waited on as a turn
#[rt::test]
async fn on_claude_a_goal_is_an_ordinary_prompt() {
    let h = plain().await;
    let after = snapshot(json!({ "turns": [turn(json!({})), completed(2, 2)],
        "items": [user("/goal Ship it", json!({ "turnId": "t2" })), assistant("Goal set: Ship it", json!({ "turnId": "t2" }))] }));
    h.thread_after_post(snapshot(json!({})), after, 8);
    let p = send(&h.ctx, json!({ "sessionId": "c1", "text": "/goal Ship it", "planMode": false, "wait": true, "timeoutMs": 5_000 }));
    tick().await;
    h.publish(done());
    let r = p.await.unwrap();
    assert_eq!((&r["outcome"], &r["turnId"], &r["reply"]), (&json!("completed"), &json!("t2"), &json!("Goal set: Ship it")));
    assert_eq!(r.get("answer"), None);
}

/// goals §5.1: the answer window runs from when the session is up — a cold session's start never eats it
#[rt::test]
async fn the_answer_window_runs_from_when_the_session_is_up() {
    // After stop_session the host starts the session before it runs the command: 20 s of that are not the answer's wait.
    let in_state = |status: &str| head(json!({ "session": { "status": status, "activeTurnId": null } }));
    let (stopped, starting) = (in_state("stopped"), in_state("starting"));
    let answered = Rc::new(Cell::new(false));
    let (landed, status_row) = (answered.clone(), goal_status_row());
    let after = move |input: &str| {
        if landed.get() {
            snapshot(json!({ "items": [user(input, json!({})), status_row] }))
        } else {
            snapshot(json!({ "head": starting, "items": [user(input, json!({}))] }))
        }
    };
    let (h, _) = goal_harness(snapshot(json!({ "head": stopped })), after, json!({ "chatSessionStatus": "stopped" })).await;
    let (clock, now) = clock();
    let p = goal(&h.ctx.at(now), goal_args("/goal status"));
    ticks(10).await;
    clock.set(clock.get() + 20_000);
    h.publish(codex(json!({ "chatSessionStatus": "starting" })));
    ticks(10).await;
    assert!(!p.is_settled(), "still starting: the window has not begun");
    answered.set(true);
    h.publish(codex(json!({})));
    let r = p.await.unwrap();
    assert_eq!((&r["outcome"], &r["answer"]), (&json!("goal"), &json!(STATUS_ANSWER)));
}

/// goals §5.1: a pause of a paused goal, or a resume of an active one, waits a settle's worth, not the whole window
#[rt::test]
async fn a_command_that_changes_nothing_waits_a_settles_worth() {
    let start = async |text: &str, status: &str| {
        let checked = snapshot(json!({ "goal": { "objective": "Ship it", "status": status, "updatedAt": stamp(3) } }));
        let before = checked.clone();
        let (h, _) = goal_harness(checked, move |input| with(&before, json!({ "items": [user(input, json!({}))] })), json!({})).await;
        let (clock, now) = clock();
        let abort = AbortController::new();
        let p = goal(&ToolContext { signal: abort.signal(), ..h.ctx.at(now) }, goal_args(text));
        ticks(10).await;
        assert!(!p.is_settled(), "{text}: it waits at all");
        clock.set(clock.get() + 1_000);
        h.publish(codex(json!({})));
        ticks(10).await;
        (h, p, abort)
    };
    for (text, status) in [("/goal pause", "paused"), ("/goal RESUME", "active")] {
        let (_h, p, _) = start(text, status).await;
        assert!(p.is_settled(), "{text} on a {status} goal: the host writes nothing, and the call does not sit out 15 s");
        let r = p.await.unwrap();
        assert_eq!(r["outcome"], "goal");
        assert_eq!(r.get("answer"), None);
        assert!(filled(r.get("hint")));
    }
    // The same pause on an active goal changes it: a second in, the call is still waiting for the host's row. (The client going away ends
    // that wait, as it ends every wait: no timer outlives the test.)
    let (_h, p, abort) = start("/goal pause", "active").await;
    assert!(!p.is_settled());
    abort.abort();
    assert_eq!(p.await.unwrap()["outcome"], "goal");
}

/// goals §5.1: an answer is cut by bytes, and says so, so the result keeps its cap
#[rt::test]
async fn an_answer_is_cut_by_bytes() {
    // A status quoting a 4 000-character objective in three-byte characters, and a detail beside it.
    let huge = activity("goal.status", json!({}), json!({ "summary": format!("Goal: {}", "語".repeat(20_000)) }));
    let (h, _) = goal_harness(snapshot(json!({})), move |input| snapshot(json!({ "items": [user(input, json!({})), huge] })), json!({})).await;
    let r = goal(&h.ctx, goal_args("/goal status")).await.unwrap();
    assert_eq!((&r["outcome"], &r["answerTruncated"]), (&json!("goal"), &json!(true)));
    assert!(result_bytes(&r["answer"]) - 2 <= 8_192);
    assert!(r["answer"].as_str().unwrap().starts_with("Goal: 語語"));
    assert!(result_bytes(&r) <= 60_000);
}

/// goals §5.7: a deploy's hold row is no answer: /goal status settles on its own status row
#[rt::test]
async fn a_deploys_hold_row_is_no_answer() {
    // The host writes one `goal.status` row when it holds a goal for a deploy; it can land between the command and its answer.
    let summary = "Goal paused for an Orquester update. It resumes by itself once the agent host has restarted.";
    let held = activity("goal.status", json!({ "heldForUpdate": true }), json!({ "summary": summary }));
    let answered = Rc::new(Cell::new(false));
    let landed = answered.clone();
    let after = move |input: &str| {
        let mut items = vec![user(input, json!({})), held.clone()];
        if landed.get() {
            items.push(goal_status_row());
        }
        snapshot(json!({ "items": items }))
    };
    let (h, _) = goal_harness(snapshot(json!({})), after, json!({})).await;
    let (clock, now) = clock();
    let p = goal(&h.ctx.at(now), goal_args("/goal status"));
    ticks(10).await;
    assert!(!p.is_settled(), "the hold's row settled nothing");
    answered.set(true);
    clock.set(clock.get() + 200);
    h.publish(codex(json!({})));
    let r = p.await.unwrap();
    assert_eq!((&r["outcome"], &r["answer"]), (&json!("goal"), &json!(STATUS_ANSWER)));
}

// --- create_session: not in messages.test.ts. Its TS tests run through the executor and the whole catalog
// (conversation.chat.test.ts), which this crate comes before; these drive the tool itself through the same cases ---

/// A daemon that opens `new` for every create, lists it from then on, and whose `new` thread answers like c1's.
async fn creating(sessions: Vec<Value>) -> Harness {
    let h = harness(sessions.clone(), snapshot(json!({}))).await;
    let project_path = h.project_path.clone();
    let api = Rc::downgrade(&h.api);
    h.api.on_fn(DaemonMethod::Post, SESSIONS, move |call| {
        let body = call.body.as_ref().unwrap();
        let created = json!({ "id": "new", "title": body["title"], "refId": body["refId"], "accountId": body.get("accountId") });
        let created = place(&project_path, chat(created));
        let listed = sessions.iter().map(|s| place(&project_path, s.clone())).chain([created.clone()]).collect();
        api.upgrade().unwrap().on(DaemonMethod::Get, SESSIONS, ok(listed));
        Ok(ok(created))
    });
    let new = h.thread(snapshot(json!({ "head": head(json!({ "id": "new" })) })));
    h.api.on(DaemonMethod::Get, "/api/sessions/new/thread", new);
    h
}

fn me(h: &Harness, over: impl FnOnce(&mut ThreadCaller)) -> CallContext {
    let mut ctx = h.ctx.legacy_wait();
    let ToolCaller::Thread(caller) = &mut ctx.base.caller else { unreachable!() };
    caller.thread_id = "c1".into();
    caller.project_path = h.project_path.clone();
    caller.cwd = h.project_path.clone();
    over(caller);
    ctx.legacy_alias = None;
    ctx.turn.caused_by = Some(CausedBy { thread_id: "c1".into(), exchange_id: "ex-1".into(), hop: 1, origin: rt::Origin::new() });
    ctx
}

fn create(ctx: CallContext, args: Value) -> Promise<Result<Answer>> {
    run(create_session_tool(), args, ctx)
}

fn posted(h: &Harness, path: &str) -> Value {
    let calls = h.api.calls.borrow();
    calls.iter().find(|call| call.method == DaemonMethod::Post && call.path == path).unwrap_or_else(|| panic!("no POST {path}")).body.clone().unwrap()
}

fn keys(answer: &Answer) -> Vec<&str> {
    answer.keys().map(String::as_str).collect()
}

/// An external create names its project and agent; it is unattended, on the default model, and answers the session once.
#[rt::test]
async fn an_external_create_opens_an_unattended_chat() {
    let h = creating(vec![chat(json!({}))]).await;
    let refused = refusal(create(h.ctx.external(), json!({ "agent": "claude" }))).await;
    assert_eq!((refused.code.as_str(), refused.message.starts_with("project is required")), ("INVALID_ARGUMENT", true));
    let refused = refusal(create(h.ctx.external(), json!({ "project": h.project_path, "agent": "claude", "reply": "wait" }))).await;
    assert_eq!(refused.message, "reply \"wait\" answers a prompt: give the first message in `prompt`.");
    let r = create(h.ctx.external(), json!({ "project": h.project_path, "agent": "claude" })).await.unwrap();
    let body = posted(&h, SESSIONS);
    assert_eq!((&body["kind"], &body["title"], &body["cwd"]), (&json!("agent-chat"), &json!("Claude Code"), &json!(h.project_path)));
    assert_eq!((&body["chat"]["unattended"], &body["chat"]["modelSelection"]["model"]), (&json!(true), &json!("default")));
    assert_eq!(keys(&r), ["sessionId", "accountId", "accountSource", "profile", "session"]);
    assert_eq!((&r["sessionId"], &r["accountId"], &r["accountSource"], &r["profile"]), (&json!("new"), &json!("system"), &json!("family-default"), &json!(null)));
}

/// A resume opens the row the list names, in the account that holds it, whatever is odd about that row or another.
#[rt::test]
async fn a_resume_survives_odd_conversation_rows() {
    let h = creating(vec![chat(json!({}))]).await;
    let rows = json!([null, { "id": "old", "agentRefId": "claude", "title": null, "home": 7 },
        { "id": "conv", "agentRefId": "claude", "title": "Past work", "updatedAt": 5, "home": "account", "accountId": "acc-1" }]);
    h.api.on(DaemonMethod::Get, "/api/agents/conversations", ok(json!({ "conversations": rows })));
    let resume = |id: &str| create(h.ctx.external(), json!({ "project": h.project_path, "resume": { "conversationId": id } }));
    let r = resume("conv").await.unwrap();
    let body = posted(&h, SESSIONS);
    assert_eq!((&body["refId"], &body["title"], &body["accountId"]), (&json!("claude"), &json!("Past work"), &json!("acc-1")));
    assert_eq!(body["chat"]["resume"], json!({ "home": "account", "conversationId": "conv" }));
    assert_eq!((&r["accountSource"], &r["accountNote"]), (&json!("inherited"), &json!("The conversation is stored in this account's home, so it resumes under it.")));
    let e = refusal(resume("gone")).await;
    assert_eq!(e.message, "No conversation \"gone\" in this project; pick one from list_conversations.");
}

/// A create that may have happened tells the agent to look before retrying; a first message that fails names the tab it opened.
#[rt::test]
async fn a_failed_create_says_what_may_exist() {
    let h = creating(vec![chat(json!({}))]).await;
    let args = || json!({ "project": h.project_path, "agent": "claude", "prompt": "go" });
    h.api.on(DaemonMethod::Post, "/api/sessions/new/turn", reply(409, json!({ "code": "COMMAND_REJECTED", "message": "no" })));
    let e = refusal(create(h.ctx.external(), args())).await;
    assert_eq!(e.code, "COMMAND_REJECTED");
    assert!(e.message.starts_with("Session new was created but its first message could not be sent: "), "{}", e.message);
    assert!(e.message.ends_with(" Send it with send_message; do not open another."), "{}", e.message);
    let detail = json::to_value(&e.detail);
    assert_eq!((&detail["sessionId"], &detail["created"]), (&json!("new"), &json!(true)));
    h.api.on(DaemonMethod::Post, SESSIONS, reply(503, json!({ "code": "HOST_UNAVAILABLE", "message": "down" })));
    let e = refusal(create(h.ctx.external(), args())).await;
    assert_eq!(e.code, "HOST_UNAVAILABLE");
    assert!(e.message.ends_with(super::CREATE_OUTCOME_UNKNOWN_HINT), "{}", e.message);
}

/// A chat's `delegate` inherits its mode, model and account, is its own child, and its reply comes as a message.
#[rt::test]
async fn a_delegated_task_is_the_callers_child_and_notifies() {
    let h = creating(vec![chat(json!({ "accountId": "acc-1" }))]).await;
    let subscriptions = agent_chat_routes::reply_subscriptions("new");
    h.api.on(DaemonMethod::Post, &subscriptions, ok(json!({ "subscriptionId": "sub-1", "commandId": "cmd-1", "delivery": "sent", "seq": 4 })));
    let r = create(me(&h, |_| ()), json!({ "prompt": "Review the diff\nwith care", "delegate": true })).await.unwrap();
    let body = posted(&h, SESSIONS);
    assert_eq!((&body["title"], &body["accountId"]), (&json!("Task: Review the diff"), &json!("acc-1")));
    assert_eq!(body["chat"]["lineage"], json!({ "parentThreadId": "c1", "relation": "delegate", "agentCreated": true }));
    assert_eq!(body["chat"]["runtimeMode"], "full-access");
    let sub = posted(&h, &subscriptions);
    assert_eq!((&sub["reply"], &sub["origin"], &sub["fromThreadId"]), (&json!("notify"), &json!("delegated"), &json!("c1")));
    assert_eq!((&r["accountSource"], &r["relation"], &r["willNotify"], &r["subscriptionId"]), (&json!("inherited"), &json!("delegate"), &json!(true), &json!("sub-1")));
}

/// A chat's children are capped: six unfinished, two levels deep; and none runs broader than the chat.
#[rt::test]
async fn a_chats_children_are_capped() {
    let child = |i: usize, over: Value| {
        let lineage = json!({ "parentThreadId": "c1", "relation": "opened", "createdAt": stamp(1), "agentCreated": true });
        chat(with(json!({ "id": format!("k{i}"), "chatSessionStatus": "running", "lineage": lineage }), over))
    };
    let full = creating([vec![chat(json!({}))], (0..6).map(|i| child(i, json!({}))).collect()].concat()).await;
    let args = || json!({ "prompt": "go" });
    assert_eq!(refusal(create(me(&full, |_| ()), args())).await.code, "DELEGATION_LIMIT");
    // One of them finished: there is room, and the opened chat is told of nothing back.
    let room = creating([vec![chat(json!({}))], (0..5).map(|i| child(i, json!({}))).collect(), vec![child(5, json!({ "chatSessionStatus": "ready" }))]].concat()).await;
    room.api.on(DaemonMethod::Post, "/api/sessions/new/turn", accepted(9));
    let r = create(me(&room, |_| ()), args()).await.unwrap();
    assert_eq!((&r["outcome"], &r["seq"], &r["relation"]), (&json!("sent"), &json!(9), &json!("opened")));
    // k1 is c1's grandchild: a chat it opened would be three deep.
    let deep = creating(vec![chat(json!({})), child(0, json!({})), child(1, json!({ "lineage": { "parentThreadId": "k0", "relation": "delegate", "createdAt": stamp(1) } }))]).await;
    let e = refusal(create(me(&deep, |caller| caller.thread_id = "k1".into()), args())).await;
    assert_eq!(e.code, "DELEGATION_LIMIT");
    assert!(e.message.contains("2 levels deep; agents may open chats only 2 levels deep"), "{}", e.message);
    let scope = create_session_tool().scope(
        json!({ "prompt": "go", "runtimeMode": "full-access" }).as_object().unwrap().clone(),
        me(&room, |caller| caller.runtime_mode = RuntimeMode::ApprovalRequired).base,
    );
    assert!(scope.await.is_err(), "a mode broader than the chat's is refused before any card");
}
