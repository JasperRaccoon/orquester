//! The box tools run directly (scope, card, run); `boxes.test.ts`, through the executor, is ported in orq-mcp-7.
use super::boxes_family;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{ApprovalPreviewSection, BoxArch, BoxOs, BoxProviderId, BoxState, SpendFamily, account_lend_routes, box_routes, machine_routes, temporary_box_routes};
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

/// The plugin's routes with one Linux provider and two sizes, and one of the owner's machines.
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
            { "kind": "linux", "providers": ["hetzner", "byo"], "fromHourlyUsd": 0.006, "maxLifetimeMinutes": null, "unavailableReason": null },
            { "kind": "macos", "providers": [], "fromHourlyUsd": null, "maxLifetimeMinutes": null, "unavailableReason": null }
        ] })))
        .on(DaemonMethod::Get, box_routes::PROVIDERS, reply(json!({ "providers": [
            provider("hetzner", "Hetzner", &["linux"], Some(240)), provider("byo", "Your machines", &["linux"], None), provider("blacksmith", "Blacksmith", &["macos"], None)
        ] })))
        .on(DaemonMethod::Get, &box_routes::offers("hetzner", orq_api_5::api_pkg::BoxKind::Linux), offers(
            "hetzner",
            json!([size("cx42", 8, 0.03, &[]), size("cx22", 2, 0.006, &["nbg1"])]),
            json!([{ "id": "hel1", "label": "Helsinki", "country": "FI" }, { "id": "nbg1", "label": "Nuremberg", "country": "DE" }]),
        ))
        .on(DaemonMethod::Get, &box_routes::offers("byo", orq_api_5::api_pkg::BoxKind::Linux), offers(
            "byo",
            json!([size("m1", 0, 0.0, &[])]),
            json!([{ "id": "own", "label": "Your machine", "country": null }]),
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

/// create_box: the card shows the cheapest plan with its worst case, and what it pinned is what is rented
#[rt::test]
async fn create_box_rents_what_its_card_showed() {
    let api = fake_api();
    let (card, result) = call(&api, "create_box", json!({ "kind": "linux", "purpose": "build" }), caller()).await.unwrap();
    let card = card.unwrap();
    assert_eq!((card.title.as_str(), card.scope_label.as_str(), card.ungrantable), ("Rent a Linux box", "Billed to your Hetzner account", Some(true)));
    assert_eq!(
        json::to_value(&rows(&card)),
        json!({
            "Provider": "Hetzner", "Size": "CX22 — 2 vCPU · 4 GB RAM · 40 GB disk", "Region": "Nuremberg (DE)", "Estimated price": "$0.006/h", "Time limit": "2 h",
            "Worst case": "$0.012 if it runs the whole 2 h"
        })
    );
    assert!(!warnings(&card).contains("runs unattended"));
    let rented = json!({ "kind": "linux", "provider": "hetzner", "size": "cx22", "region": "nbg1", "lifetimeMinutes": 120, "purposeNote": "build" });
    assert_eq!(posted(&api, temporary_box_routes::LIST), [rented]);
    assert_eq!(
        result,
        json!({
            "box_id": "tmp-1", "kind": "linux", "provider": "hetzner", "os": "linux", "arch": "arm64", "hourly_usd": 0.006, "deadline": "2026-10-20T02:00:00.000Z",
            "note": "Ready and empty: Orquester copied nothing into it. It bills until destroy_box, its deadline, or this chat closing."
        })
    );
}

/// create_box refuses what the offers do not have, naming what they do
#[rt::test]
async fn create_box_checks_the_choice_against_the_offers() {
    for (args, code, text) in [
        (json!({ "size": "cx22", "region": "hel1" }), "INVALID_ARGUMENT", "Regions: nbg1."),
        (json!({ "size": "big" }), "INVALID_ARGUMENT", "Sizes: cx42, cx22."),
        (json!({ "provider": "linode" }), "INVALID_ARGUMENT", "hetzner, byo"),
        (json!({ "lifetime_minutes": 300 }), "INVALID_ARGUMENT", "at most 240 with Hetzner"),
        (json!({ "kind": "macos" }), "BOX_PROVIDER_NOT_CONFIGURED", "Settings › Plugins › Ephemeral AI VMs: Blacksmith. macOS boxes need"),
        (json!({ "kind": "windows" }), "BOX_PROVIDER_NOT_CONFIGURED", "No provider that rents Windows boxes"),
    ] {
        let api = fake_api();
        let mut full = json!({ "kind": "linux", "purpose": "build" });
        full.as_object_mut().unwrap().extend(args.as_object().unwrap().clone());
        let error = call(&api, "create_box", full, caller()).await.unwrap_err();
        assert_eq!(error.code(), Some(code), "{}", error.message());
        assert!(error.message().contains(text), "{}", error.message());
        assert!(posted(&api, temporary_box_routes::LIST).is_empty());
    }
    let off = call(&FakeDaemonApi::new(), "create_box", json!({ "kind": "linux", "purpose": "build" }), caller()).await.unwrap_err();
    assert_eq!(off.code(), Some("BOXES_DISABLED"));
}

/// create_box destroys a box that does not become ready, and rents nothing without a card's pins
#[rt::test]
async fn create_box_gives_up_and_fails_closed() {
    for (code, reason) in [("BOX_NOT_READY", "provisioning-failed"), ("CANCELLED", "agent")] {
        let api = fake_api();
        api.optional.borrow_mut().box_wait_ready = Some(Rc::new(move |_, _, _| Box::pin(async move { Ok(Err(DaemonRefusal::new(code, "Not ready."))) })));
        let error = call(&api, "create_box", json!({ "kind": "linux", "purpose": "build" }), caller()).await.unwrap_err();
        assert_eq!(error.code(), Some(code));
        let last = api.calls.borrow().last().unwrap().clone();
        assert_eq!((last.method, last.path), (DaemonMethod::Delete, temporary_box_routes::box_("tmp-1")));
        assert_eq!(last.query.unwrap()["reason"], reason);
    }
    let api = fake_api();
    let tool = boxes_family().iter().find(|tool| tool.name == "create_box").unwrap().clone();
    let args = json!({ "kind": "linux", "purpose": "build" }).as_object().unwrap().clone();
    let error = tool.run(args, CallContext::new(scope_context(&api, caller()), CallTurn::external())).await.unwrap_err();
    assert_eq!(error.code(), Some("PERMISSION_DENIED"));
    assert!(posted(&api, temporary_box_routes::LIST).is_empty());
}

/// The owner's machine is lent without a card only while it is Free use with Commands and SSH on
#[rt::test]
async fn a_free_use_machine_needs_no_card() {
    for (visibility, commands, carded) in [("free", true, false), ("ask", true, true), ("free", false, true)] {
        let api = fake_api().on(DaemonMethod::Get, machine_routes::LIST, reply(json!({ "machines": [{ "boxId": "m1", "visibility": visibility, "capabilities": { "commands": commands } }] })));
        let (card, _) = call(&api, "create_box", json!({ "kind": "linux", "provider": "byo", "purpose": "build" }), caller()).await.unwrap();
        assert_eq!(card.as_ref().map(|card| card.title.as_str()), carded.then_some("Use your machine: M1"));
        assert_eq!(posted(&api, temporary_box_routes::LIST).len(), 1);
    }
    // One the daemon does not list: a card.
    let (card, _) = call(&fake_api(), "create_box", json!({ "kind": "linux", "provider": "byo", "purpose": "build" }), caller()).await.unwrap();
    assert!(card.is_some());
}

fn lend(id: &str, box_id: &str) -> Value {
    json!({ "boxId": box_id, "id": id, "accountId": format!("acct-{id}"), "agent": "claude", "label": format!("{id}@acme.dev"), "threadId": "me", "purposeNote": "eval",
        "createdAt": "2026-11-03T17:40:00.000Z", "expiresAt": "2026-11-03T21:40:00.000Z", "tokenExpiresAt": "2026-11-03T19:40:00.000Z", "status": "active", "statusMessage": null, "home": "/h" })
}

/// list_boxes shows an owner's machine only while the daemon lists it, and the lends even when no box can be rented
#[rt::test]
async fn list_boxes_hides_unlisted_machines_and_keeps_the_lends() {
    let boxes = json!({ "boxes": [
        box_summary(|r#box| r#box.estimated_cost_usd = 0.01234),
        box_summary(|r#box| (r#box.id, r#box.provider) = ("m1".into(), BoxProviderId::Byo)),
        box_summary(|r#box| (r#box.id, r#box.provider, r#box.os) = ("hidden".into(), BoxProviderId::Byo, Some(BoxOs::Darwin)))
    ] });
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, temporary_box_routes::LIST, reply(boxes))
        .on(DaemonMethod::Get, account_lend_routes::ALL, reply(json!({ "lends": [lend("ada", "box-1")] })))
        .on(DaemonMethod::Get, machine_routes::LIST, reply(json!({ "machines": [{ "boxId": "m1" }] })));
    let (_, listed) = call(&api, "list_boxes", json!({}), caller()).await.unwrap();
    let ids: Vec<&Value> = listed["boxes"].as_array().unwrap().iter().map(|r#box| &r#box["box_id"]).collect();
    assert_eq!(ids, ["box-1", "m1"]);
    assert_eq!(listed["boxes"][0]["estimated_cost_usd"], json!(0.01));
    api.on(DaemonMethod::Get, temporary_box_routes::LIST, DaemonResponse { status: 409, body: json!({ "code": "BOXES_DISABLED", "message": "off" }) });
    let (_, listed) = call(&api, "list_boxes", json!({}), caller()).await.unwrap();
    assert_eq!(listed["boxes"], json!([]));
    assert_eq!(listed["lent_accounts"][0]["id"], "acct-ada");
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
