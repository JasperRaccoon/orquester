//! The box tools run directly (scope, card, run); `boxes.test.ts`, through the executor, is ported in orq-mcp-7.
use super::boxes_family;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{ApprovalPreviewSection, BoxArch, BoxState, SpendFamily, account_lend_routes, box_routes, temporary_box_routes};
use orq_boxes_temporary_1::boxes::temporary::testing::box_summary;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonRefusal, DaemonResponse};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalPreview, CallApproval, CallApprovalOutcome, CallContext, CallTurn, ScopeContext, ThreadCaller};
use rt::abort::AbortController;
use rt::{Result, json};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

fn reply(body: Value) -> DaemonResponse {
    DaemonResponse { status: 200, body }
}

fn caller() -> ThreadCaller {
    ThreadCaller {
        thread_id: "me".into(),
        title: "Game".into(),
        project_path: "/w/acme/game".into(),
        workspace: "acme".into(),
        cwd: "/w/acme/game/sub".into(),
        box_paths: None,
        project_box_id: None,
        agent_id: json::from_value(json!("claude")).unwrap(),
        call_id: "c1".into(),
        runtime_mode: RuntimeMode::FullAccess,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    }
}

fn scope_context(api: &Rc<FakeDaemonApi>, caller: ThreadCaller) -> ScopeContext {
    let now = Rc::new(|| rt::date::parse_ms("2026-11-03T18:00:00.000Z").unwrap());
    ScopeContext { api: api.clone(), signal: AbortController::new().signal(), now, caller: caller.into() }
}

fn provider(id: &str, label: &str, kinds: &[&str], max: Option<i64>) -> Value {
    json!({ "id": id, "label": label, "kinds": kinds, "website": "", "credentialsUrl": "", "credentialFields": [], "status": "connected", "error": null, "keyHint": "abcd",
        "accountNote": null, "maxLifetimeMinutes": max })
}

/// The plugin's routes with one Linux provider and two sizes.
fn fake_api() -> Rc<FakeDaemonApi> {
    let offers = |provider: &str, sizes: Value, regions: Value| {
        reply(json!({ "provider": provider, "kind": "linux", "sizes": sizes, "regions": regions, "images": [], "priceSource": "live", "fetchedAt": "2026-10-20T00:00:00.000Z" }))
    };
    let size = |id: &str, vcpu: i64, hourly: f64, regions: &[&str]| {
        json!({ "id": id, "label": id.to_uppercase(), "vcpu": vcpu, "ramGb": 4, "diskGb": 40, "gpu": null, "hourlyUsd": hourly, "regions": regions })
    };
    let ready = Rc::new(|id: String, _: i64, _| -> rt::LocalBoxFuture<'static, _> {
        Box::pin(async move { Ok(Ok(box_summary(|r#box| (r#box.id, r#box.arch) = (id, Some(BoxArch::Arm64))))) })
    });
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, box_routes::KINDS, reply(json!({ "kinds": [
            { "kind": "linux", "providers": ["hetzner"], "fromHourlyUsd": 0.006, "maxLifetimeMinutes": null, "unavailableReason": null },
            { "kind": "macos", "providers": [], "fromHourlyUsd": null, "maxLifetimeMinutes": null, "unavailableReason": null }
        ] })))
        .on(DaemonMethod::Get, box_routes::PROVIDERS, reply(json!({ "providers": [
            provider("hetzner", "Hetzner", &["linux"], Some(240)), provider("blacksmith", "Blacksmith", &["macos"], None)
        ] })))
        .on(DaemonMethod::Get, &box_routes::offers("hetzner", orq_api_5::api_pkg::BoxKind::Linux), offers(
            "hetzner",
            json!([size("cx42", 8, 0.03, &[]), size("cx22", 2, 0.006, &["nbg1"])]),
            json!([{ "id": "hel1", "label": "Helsinki", "country": "FI" }, { "id": "nbg1", "label": "Nuremberg", "country": "DE" }]),
        ))
        .on(DaemonMethod::Post, temporary_box_routes::LIST, reply(json!({ "box": box_summary(|r#box| (r#box.id, r#box.state, r#box.os) = ("tmp-1".into(), BoxState::Provisioning, None)) })))
        .on(DaemonMethod::Delete, &format!("{}/*", temporary_box_routes::LIST), reply(json!({ "box": box_summary(|r#box| r#box.state = BoxState::Destroyed) })));
    api.optional.borrow_mut().box_wait_ready = Some(ready);
    api
}

/// The tool's own path: its claim, its card when it takes one, then its run with the card's pins.
async fn call(api: &Rc<FakeDaemonApi>, name: &str, args: Value, caller: ThreadCaller) -> Result<(Option<ApprovalPreview>, Value)> {
    let tool = boxes_family().iter().find(|tool| tool.name == name).unwrap().clone();
    let args = args.as_object().unwrap().clone();
    let base = scope_context(api, caller);
    let scope = tool.scope(args.clone(), base.clone()).await?;
    let card = match tool.spend_family.resolve(&args, &scope)? {
        Some(_) => Some(tool.approval(args.clone(), base.clone()).unwrap().await?),
        None => None,
    };
    let mut ctx = CallContext::new(base, CallTurn::external());
    ctx.approval = card.as_ref().map(|card| CallApproval { pins: card.pins.clone(), ..CallApproval::new(CallApprovalOutcome::Approved) });
    let result = tool.run(args, ctx).await?;
    Ok((card, Value::Object(result.as_object().unwrap().clone())))
}

/// Every `fields` row of a card, by label.
fn rows(card: &ApprovalPreview) -> IndexMap<String, String> {
    let fields = card.sections.iter().filter_map(|section| if let ApprovalPreviewSection::Fields { rows, .. } = section { Some(rows) } else { None });
    fields.flatten().map(|row| (row.label.clone(), row.value.clone())).collect()
}

fn warnings(card: &ApprovalPreview) -> String {
    card.sections.iter().filter_map(|section| if let ApprovalPreviewSection::Warning { text, .. } = section { Some(text.as_str()) } else { None }).collect::<Vec<_>>().join("\n")
}

fn posted(api: &FakeDaemonApi, path: &str) -> Vec<Value> {
    api.calls.borrow().iter().filter(|call| call.method == DaemonMethod::Post && call.path == path).map(|call| call.body.clone().unwrap()).collect()
}

/// create_box destroys the box of a wait the daemon cancelled, and rents nothing without a card's pins
#[rt::test]
async fn create_box_gives_up_and_fails_closed() {
    let api = fake_api();
    api.optional.borrow_mut().box_wait_ready = Some(Rc::new(|_, _, _| Box::pin(async { Ok(Err(DaemonRefusal::new("CANCELLED", "Not ready."))) })));
    let error = call(&api, "create_box", json!({ "kind": "linux", "purpose": "build" }), caller()).await.unwrap_err();
    assert_eq!(error.code(), Some("CANCELLED"));
    let last = api.calls.borrow().last().unwrap().clone();
    assert_eq!((last.method, last.path), (DaemonMethod::Delete, temporary_box_routes::box_("tmp-1")));
    assert_eq!(last.query.unwrap()["reason"], "agent");
    let api = fake_api();
    let tool = boxes_family().iter().find(|tool| tool.name == "create_box").unwrap().clone();
    let args = json!({ "kind": "linux", "purpose": "build" }).as_object().unwrap().clone();
    let error = tool.run(args, CallContext::new(scope_context(&api, caller()), CallTurn::external())).await.unwrap_err();
    assert_eq!(error.code(), Some("PERMISSION_DENIED"));
    assert!(posted(&api, temporary_box_routes::LIST).is_empty());
}

fn lend(id: &str, box_id: &str) -> Value {
    json!({ "boxId": box_id, "id": id, "accountId": format!("acct-{id}"), "agent": "claude", "label": format!("{id}@acme.dev"), "threadId": "me", "purposeNote": "eval",
        "createdAt": "2026-11-03T17:40:00.000Z", "expiresAt": "2026-11-03T21:40:00.000Z", "tokenExpiresAt": "2026-11-03T19:40:00.000Z", "status": "active", "statusMessage": null, "home": "/h" })
}

/// box_lend_accounts lends what the preview resolved, as its card showed it
#[rt::test]
async fn lending_posts_what_the_card_pinned() {
    let api = fake_api()
        .on(DaemonMethod::Get, temporary_box_routes::LIST, reply(json!({ "boxes": [box_summary(|_| {}), box_summary(|r#box| (r#box.id, r#box.state) = ("old".into(), BoxState::Destroyed))] })))
        .on(DaemonMethod::Post, &account_lend_routes::preview("box-1"), reply(json!({
            "accounts": [
                { "accountId": "acct-a", "agent": "claude", "label": "ada@acme.dev", "tokenExpiresAt": "2026-11-03T19:40:00.000Z", "alreadyLent": true },
                { "accountId": "acct-b", "agent": "codex", "label": "bob@acme.dev", "tokenExpiresAt": "2026-11-13T08:00:00.000Z", "alreadyLent": false }
            ],
            "minutes": 90, "expiresAt": "2026-11-03T21:40:00.000Z", "boxLabel": "Hetzner"
        })))
        .on(DaemonMethod::Post, &account_lend_routes::box_("box-1"), reply(json!({ "boxId": "box-1", "appdir": "/app", "lent": [lend("ada", "box-1")] })));
    let args = json!({ "claude": ["ada"], "codex": ["bob"], "purpose": "eval", "minutes": 1440 });
    let (card, result) = call(&api, "box_lend_accounts", args, ThreadCaller { workflow_owned: true, ..caller() }).await.unwrap();
    let card = card.unwrap();
    assert_eq!(card.title, "Lend 2 accounts to a VM");
    assert_eq!(
        json::to_value(&rows(&card)),
        json!({
            "VM": "Hetzner", "Time limit": "1 h 30 min from approval, at most until the VM's own time limit",
            "ada@acme.dev": "Claude · current token valid until 19:40 UTC · already lent: approving replaces its end time",
            "bob@acme.dev": "Codex · current token valid until Nov 13, 08:00 UTC"
        })
    );
    assert!(warnings(&card).contains("runs unattended"));
    assert!(warnings(&card).ends_with("Codex tokens last about 10 days. Current tokens: bob@acme.dev until Nov 13, 08:00 UTC."));
    assert_eq!(
        posted(&api, &account_lend_routes::box_("box-1")),
        [json!({ "accounts": [{ "agent": "claude", "accountId": "acct-a" }, { "agent": "codex", "accountId": "acct-b" }], "minutes": 90, "purposeNote": "eval" })]
    );
    assert_eq!(result["accounts"][0]["id"], "acct-ada");
    let tool = boxes_family().iter().find(|tool| tool.name == "box_lend_accounts").unwrap().clone();
    assert_eq!(tool.spend_family.fixed(), Some(&Some(SpendFamily::Accounts)));
}

/// box_return_accounts ends the named lends of the one VM, and says which names were not lent
#[rt::test]
async fn returning_ends_the_named_lends() {
    let ended = Rc::new(RefCell::new(Vec::new()));
    let paths = ended.clone();
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, account_lend_routes::ALL, reply(json!({ "lends": [lend("ada", "box-1"), lend("eve", "box-1")] })))
        .on_fn(DaemonMethod::Delete, "/api/*", move |call| {
            paths.borrow_mut().push(call.path.clone());
            Ok(reply(json!({})))
        });
    let (_, result) = call(&api, "box_return_accounts", json!({ "claude": ["ADA", "bob"], "codex": ["eve"] }), caller()).await.unwrap();
    assert_eq!(result, json!({ "box_id": "box-1", "returned": [{ "agent": "claude", "label": "ada@acme.dev", "id": "acct-ada" }], "not_lent": ["bob", "eve"] }));
    assert_eq!(*ended.borrow(), [account_lend_routes::lend("box-1", "ada")]);
    api.on(DaemonMethod::Get, account_lend_routes::ALL, reply(json!({ "lends": [lend("ada", "box-1"), lend("eve", "box-2")] })));
    let error = call(&api, "box_return_accounts", json!({}), caller()).await.unwrap_err();
    assert!(error.message().ends_with("pass box_id (box-1, box-2)."), "{}", error.message());
}
