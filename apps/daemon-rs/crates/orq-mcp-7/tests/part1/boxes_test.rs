//! Port of apps/daemon/src/mcp/tools/boxes.test.ts
//!
//! The box tools through the executor: chat-only schemas and their validation; `create_box`'s spend card (every
//! permission mode, workflow-owned chats included, never a grant, refused while planning) with the plan it shows pinned into the create;
//! approve, deny, timeout and abort with the real approval-card registry; readiness failures and cancellation destroying the box; the "set
//! up a provider" refusal; and the operation tools' mapping over `DaemonApi` with the caller's principal forced.
use crate::assert_matches_re;
use crate::support::*;
use async_trait::async_trait;
use orq_agent_chat_2::agent_chat::tool_approvals::{
    ToolApprovalClock, ToolApprovalHooks, ToolApprovalOpenInput, ToolApprovalRegistry, ToolApprovalRegistryOptions, ToolApprovalTimer,
};
use orq_api_5::api_pkg::{
    ApprovalFamily, ApprovalKind, BoxArch, BoxDestroyedReason, BoxKind, BoxOs, BoxProviderId, BoxState, BoxSummary, account_lend_routes, box_path_map_for,
    box_routes, host_to_box_path, machine_routes, temporary_box_routes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{CallerPrincipal, RUNTIME_MODES, RuntimeMode, SpendFamily};
use orq_boxes_temporary_1::boxes::temporary::testing::{ManualClock, box_summary};
use orq_boxes_temporary_1::boxes::temporary::tools::TemporaryBoxClock;
use orq_contracts_1::mcp::daemon_api_contract::{
    BoxBackgroundResult, BoxExecResult, BoxForegroundResult, BoxForwardResult, BoxJobOutput, BoxOutputTail, BoxShell, BoxTransferKind, BoxTransferResult,
    DaemonApi, DaemonOperationOptions, DaemonOutcome, DaemonRefusal,
};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, audience_schema, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    ApprovalOutcome, ApprovalPort, ApprovalRequest, Audience, CallApproval, CallApprovalOutcome, CallContext, CallTurn, CallerExchange, Grant,
    GrantQuery, ScopeClaim, ScopeContext, ScopeReads, ThreadCaller, Tier, ToolCaller, WorkflowInGrant,
};
use orq_mcp_gate_1::mcp::gate::policy::{GateDecision, GateDenyCode, GateFacts, GateInput, gate};
use orq_mcp_tools_1::mcp::tools::boxes::boxes_family;
use rt::abort::{AbortController, AbortSignal};
use rt::{Deferred, Promise, json};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

type Api = Rc<FakeDaemonApi>;
type Port = Rc<FakeApprovalPort>;
/// The tool's answer, or its refusal's code and message.
type Outcome = Result<Value, (String, String)>;

fn provider(over: Value) -> Value {
    let hetzner = json!({
        "id": "hetzner", "label": "Hetzner", "kinds": ["linux"], "website": "https://hetzner.com", "credentialsUrl": "https://console.hetzner.cloud",
        "credentialFields": [], "status": "connected", "error": null, "keyHint": "abcd", "accountNote": null, "maxLifetimeMinutes": null,
    });
    with(hetzner, over)
}
fn providers(byo: Option<Value>) -> Value {
    let mut providers = vec![
        provider(json!({})),
        provider(json!({ "id": "vultr", "label": "Vultr", "kinds": ["linux", "windows"], "maxLifetimeMinutes": 240 })),
        provider(json!({ "id": "blacksmith", "label": "Blacksmith", "kinds": ["macos"], "status": "not-configured", "maxLifetimeMinutes": 7200 })),
    ];
    providers.extend(byo);
    json!({ "providers": providers })
}
/// The owner's own machines, as a provider.
fn byo(kinds: &[&str]) -> Option<Value> {
    Some(provider(json!({ "id": "byo", "label": "Your machines", "kinds": kinds, "keyHint": null })))
}
fn kinds() -> Value {
    let no_tailscale = "Tailscale is not set up on this desktop";
    json!({ "kinds": [
        { "kind": "linux", "providers": ["hetzner", "vultr"], "fromHourlyUsd": 0.006, "maxLifetimeMinutes": null, "unavailableReason": null },
        { "kind": "macos", "providers": [], "fromHourlyUsd": null, "maxLifetimeMinutes": 7200, "unavailableReason": null },
        { "kind": "windows", "providers": ["vultr"], "fromHourlyUsd": 0.05, "maxLifetimeMinutes": null, "unavailableReason": no_tailscale },
    ] })
}
fn offers() -> Value {
    json!({
        "provider": "hetzner", "kind": "linux",
        "sizes": [
            { "id": "cx42", "label": "CX42", "vcpu": 8, "ramGb": 16, "diskGb": 160, "gpu": null, "hourlyUsd": 0.03, "regions": [] },
            { "id": "cx22", "label": "CX22", "vcpu": 2, "ramGb": 4, "diskGb": 40, "gpu": null, "hourlyUsd": 0.006, "regions": ["nbg1", "fsn1"] },
        ],
        "regions": [
            { "id": "hel1", "label": "Helsinki", "country": "FI" },
            { "id": "nbg1", "label": "Nuremberg", "country": "DE" },
            { "id": "fsn1", "label": "Falkenstein", "country": "DE" },
        ],
        "images": [], "priceSource": "live", "fetchedAt": "2026-10-20T00:00:00.000Z",
    })
}
fn temporary(id: &str) -> BoxSummary {
    box_summary(|summary| summary.id = id.into())
}
fn destroyed(id: &str) -> BoxSummary {
    box_summary(|summary| {
        summary.id = id.into();
        summary.state = BoxState::Destroyed;
    })
}

/// One box operation asked of the daemon.
struct BoxCall {
    op: &'static str,
    args: Value,
    principal: Option<CallerPrincipal>,
}
type Ops = Rc<RefCell<Vec<BoxCall>>>;
fn record(ops: &Ops, op: &'static str, args: Value, opts: DaemonOperationOptions) {
    ops.borrow_mut().push(BoxCall { op, args, principal: opts.principal });
}

/// The daemon's box routes and operations, faked; every operation records the principal it acted for.
struct World {
    root: Rc<Root>,
    api: Api,
    ops: Ops,
    created: Rc<RefCell<Vec<Value>>>,
    /// Each destroy, `[path, query]`.
    deleted: Rc<RefCell<Vec<Value>>>,
    ready: Rc<RefCell<Option<DaemonOutcome<BoxSummary>>>>,
}
impl World {
    fn new() -> Self {
        Self::on(Rc::new(Root::new("mcp-boxes-", &["acme/game/sub", "acme/other"])))
    }
    /// A daemon of its own on the directories of another one.
    fn on(root: Rc<Root>) -> Self {
        let world =
            Self { api: bare(&root), root, ops: Rc::default(), created: Rc::default(), deleted: Rc::default(), ready: Rc::default() };
        let (created, deleted) = (world.created.clone(), world.deleted.clone());
        world
            .api
            .serve("GET", box_routes::KINDS, 200, kinds())
            .serve("GET", box_routes::PROVIDERS, 200, providers(None))
            .serve("GET", &box_routes::offers("hetzner", BoxKind::Linux), 200, offers())
            .serve_fn("POST", temporary_box_routes::LIST, move |call| {
                created.borrow_mut().push(call.body.clone().unwrap());
                let provisioning = box_summary(|summary| {
                    summary.id = "tmp-1".into();
                    summary.state = BoxState::Provisioning;
                    summary.os = None;
                    summary.arch = None;
                });
                reply(200, json!({ "box": provisioning }))
            })
            .serve("GET", account_lend_routes::ALL, 200, json!({ "lends": [] }))
            .serve_fn("DELETE", &format!("{}/*", temporary_box_routes::LIST), move |call| {
                deleted.borrow_mut().push(json!([call.path, call.query]));
                let mut gone = destroyed("tmp-1");
                gone.destroyed_reason = Some(BoxDestroyedReason::Agent);
                reply(200, json!({ "box": gone }))
            });
        let mut listed = temporary("tmp-1");
        listed.estimated_cost_usd = 0.01234;
        world.serve_boxes(&[listed]);
        world.wire();
        world
    }
    fn serve_boxes(&self, boxes: &[BoxSummary]) {
        self.api.serve("GET", temporary_box_routes::LIST, 200, json!({ "boxes": boxes }));
    }
    fn wire(&self) {
        let mut optional = self.api.optional.borrow_mut();
        let (ops, ready) = (self.ops.clone(), self.ready.clone());
        optional.box_wait_ready = Some(Rc::new(move |box_id, timeout_ms, opts| {
            record(&ops, "waitReady", json!([box_id, timeout_ms]), opts);
            let outcome = ready.borrow().clone().unwrap_or_else(|| {
                Ok(box_summary(|summary| {
                    summary.id = box_id;
                    summary.os = Some(BoxOs::Linux);
                    summary.arch = Some(BoxArch::Arm64);
                    summary.hourly_usd = Some(0.006);
                }))
            });
            Box::pin(async { Ok(outcome) })
        }));
        let ops = self.ops.clone();
        optional.box_exec = Some(Rc::new(move |box_id, request, opts| {
            record(&ops, "exec", json!([box_id, request]), opts);
            let result = if request.background {
                BoxExecResult::Background(BoxBackgroundResult {
                    shell: BoxShell::Bash,
                    job_id: "job-1".into(),
                    started_at: "2026-10-20T00:00:00.000Z".into(),
                })
            } else {
                BoxExecResult::Foreground(BoxForegroundResult {
                    shell: request.shell.unwrap_or(BoxShell::Bash),
                    exit_code: Some(0),
                    signal: None,
                    timed_out: false,
                    connection_lost: false,
                    duration_ms: 12,
                    stdout: BoxOutputTail { text: "tail".into(), bytes: 90_000, truncated: true },
                    stderr: BoxOutputTail::default(),
                })
            };
            Box::pin(async { Ok(Ok(result)) })
        }));
        let ops = self.ops.clone();
        optional.box_job_output = Some(Rc::new(move |box_id, job_id, wait_ms, opts| {
            record(&ops, "jobOutput", json!([box_id, job_id, wait_ms]), opts);
            let output = BoxOutputTail { text: "done\n".into(), bytes: 5, truncated: false };
            let job = BoxJobOutput { job_id, running: false, exit_code: Some(0), signal: None, output, started_at: None, finished_at: None, lost: None };
            Box::pin(async { Ok(Ok(job)) })
        }));
        let ops = self.ops.clone();
        optional.box_upload = Some(Rc::new(move |box_id, request, opts| {
            record(&ops, "upload", json!([box_id, request]), opts);
            let remote_path = format!("/root/{}", request.remote_path);
            let moved = BoxTransferResult { kind: BoxTransferKind::File, bytes: 3, local_path: request.local_path, remote_path };
            Box::pin(async { Ok(Ok(moved)) })
        }));
        let ops = self.ops.clone();
        optional.box_download = Some(Rc::new(move |box_id, request, opts| {
            record(&ops, "download", json!([box_id, request]), opts);
            Box::pin(async { Ok(Err(DaemonRefusal::new("ALREADY_EXISTS", "local_path already exists"))) })
        }));
        let ops = self.ops.clone();
        optional.box_forward_port = Some(Rc::new(move |box_id, port, opts| {
            record(&ops, "forward", json!([box_id, port]), opts);
            let url = "http://127.0.0.1:41234/".to_owned();
            Box::pin(async move { Ok(Ok(BoxForwardResult { url, host_port: Some(41234), box_port: port, ..Default::default() })) })
        }));
    }
    fn project(&self) -> String {
        self.root.join("acme/game")
    }
    fn chat(&self) -> ThreadCaller {
        let project = self.project();
        ThreadCaller { title: "Game".into(), cwd: format!("{project}/sub"), call_id: "c1".into(), ..chat_of(&project) }
    }
    fn planning(&self) -> ThreadCaller {
        ThreadCaller { planning: true, ..self.chat() }
    }
    /// The chat's call, every card approved.
    async fn call(&self, name: &str, args: Value) -> Outcome {
        self.call_as(self.chat(), name, args).await
    }
    async fn call_as(&self, caller: impl Into<ToolCaller>, name: &str, args: Value) -> Outcome {
        self.call_with(caller, &FakeApprovalPort::new(), name, args).await
    }
    async fn call_with(&self, caller: impl Into<ToolCaller>, port: &Port, name: &str, args: Value) -> Outcome {
        self.start(caller, port.clone(), AbortSignal::never(), name, args).await
    }
    /// The call, running.
    fn start(&self, caller: impl Into<ToolCaller>, port: Rc<dyn ApprovalPort>, signal: AbortSignal, name: &str, args: Value) -> Promise<Outcome> {
        let deps = ExecutorDeps { approvals: Some(Some(port)), ..Default::default() };
        let env = CallEnv { caller: caller.into(), api: self.api.clone() as Rc<dyn DaemonApi>, signal, principal: None };
        let call = ToolCall::new(name, args);
        rt::spawn(async move {
            let result = execute_tool_call(&deps, call, env).await;
            if is_error(&result) { Err((code(&result), message(&result))) } else { Ok(body(&result)) }
        })
    }
    /// The last operation's arguments.
    fn last_op(&self) -> Value {
        self.ops.borrow().last().unwrap().args.clone()
    }
    fn deleted(&self) -> Vec<Value> {
        self.deleted.borrow().clone()
    }
    fn created(&self) -> Vec<Value> {
        self.created.borrow().clone()
    }
}
/// A daemon with no box backend.
fn bare(root: &Root) -> Api {
    let api = FakeDaemonApi::new();
    api.set_roots(&root.path);
    api
}
fn create_args(more: Value) -> Value {
    with(json!({ "kind": "linux", "purpose": "build the engine on Linux" }), more)
}
/// The refusal's message, its code checked.
#[track_caller]
fn denied(outcome: Outcome, code: &str) -> String {
    let (actual, message) = outcome.expect_err(code);
    assert_eq!(actual, code, "{message}");
    message
}
fn section(card: &ApprovalRequest, kind: &str) -> Vec<Value> {
    card.sections.iter().map(json::to_value).filter(|section| section["kind"] == kind).collect()
}
fn rows(card: &ApprovalRequest) -> Vec<Value> {
    section(card, "fields").iter().flat_map(|section| list(&section["rows"]).to_vec()).collect()
}
fn row(card: &ApprovalRequest, label: &str) -> String {
    text_of(rows(card).iter().find(|row| row["label"] == label).unwrap_or_else(|| panic!("no row {label}")), "value")
}
fn warnings(card: &ApprovalRequest) -> Vec<String> {
    section(card, "warning").iter().map(|section| text_of(section, "text")).collect()
}
fn warns(card: &ApprovalRequest, part: &str) -> bool {
    warnings(card).iter().any(|text| text.contains(part))
}

// Schemas and audience

/// the box tools are chat-only; schemas refuse bad and unknown arguments
#[rt::test]
async fn schemas_and_audience() {
    let w = World::new();
    for tool in boxes_family().iter() {
        denied(w.call_as(EXTERNAL, &tool.name, json!({})).await, "TOOL_NOT_FOUND");
    }
    let takes = |name: &str, args: Value| {
        let family = boxes_family();
        audience_schema(family.iter().find(|tool| tool.name == name).unwrap(), Audience::Chat).safe_parse(&args).is_ok()
    };
    assert!(takes("create_box", create_args(json!({}))));
    assert!(takes("box_exec", json!({ "box_id": "b", "command": "ls", "shell": "powershell", "timeout_seconds": 7200 })));
    for (name, args, why) in [
        ("create_box", json!({ "kind": "solaris", "purpose": "x" }), "an unknown kind"),
        ("create_box", json!({ "kind": "linux" }), "purpose is required"),
        ("create_box", create_args(json!({ "lifetime_minutes": 5 })), "too short"),
        ("create_box", create_args(json!({ "lifetime_minutes": 90.5 })), "no integer"),
        ("create_box", create_args(json!({ "threadId": "other" })), "unknown keys are refused"),
        ("box_exec", json!({ "box_id": "b", "command": "ls", "timeout_seconds": 7201 }), "too long"),
        ("box_exec", json!({ "box_id": "b", "command": "ls", "shell": "zsh" }), "an unknown shell"),
        ("box_exec_output", json!({ "box_id": "b", "job_id": "j", "wait_seconds": 601 }), "too long a wait"),
        ("box_forward_port", json!({ "box_id": "b", "port": 70_000 }), "no port"),
        ("box_upload", json!({ "box_id": "b", "local_path": "a" }), "remote_path is required"),
    ] {
        assert!(!takes(name, args), "{name}: {why}");
    }
}

// The gate

/// gate: a spend tool cards in every mode, for a workflow-owned chat too, and is refused while planning
#[test]
fn gate_a_spend_tool_cards_in_every_mode() {
    let decide = |caller: ThreadCaller| {
        gate(&GateInput {
            tool: "create_box".into(),
            tier: Tier::Act,
            admin_family: None,
            plan_safe: false,
            spend_family: Some(SpendFamily::Boxes),
            caller,
            scope: ScopeClaim { reads: ScopeReads::None, writes: true, ..Default::default() },
            facts: GateFacts::default(),
        })
    };
    let chat = || chat_of("/w/acme/game");
    for runtime_mode in RUNTIME_MODES.iter().copied() {
        for workflow_owned in [false, true] {
            let decision = decide(ThreadCaller { runtime_mode, workflow_owned, ..chat() });
            let GateDecision::Card(card) = decision else { panic!("{runtime_mode} {workflow_owned}: {decision:?}") };
            assert_eq!((card.approval_kind, card.family, card.cross_project), (ApprovalKind::Spend, ApprovalFamily::Boxes, false));
        }
    }
    let planning = decide(ThreadCaller { planning: true, ..chat() });
    assert!(matches!(planning, GateDecision::Deny { code: GateDenyCode::PermissionDenied, .. }), "{planning:?}");
}

// create_box

/// create_box in full access still opens a card: the plan (cheapest provider, size, first region), its price and worst case; no grant
#[rt::test]
async fn create_box_card() {
    let w = World::new();
    let port = FakeApprovalPort::new();
    let created = w.call_with(w.chat(), &port, "create_box", create_args(json!({}))).await.unwrap();
    assert_eq!(card_count(&port), 1);
    let shown = card(&port, 0);
    assert_eq!((shown.kind, shown.family), (ApprovalKind::Spend, ApprovalFamily::Boxes));
    assert_matches_re!(shown.title, r"Linux");
    assert_matches_re!(shown.scope.label, r"Hetzner");
    assert_eq!(shown.grant_options, []);
    assert_eq!(port.grant_queries.borrow().len(), 0, "no grant is ever looked for");
    assert_eq!(row(&shown, "Provider"), "Hetzner");
    assert_matches_re!(row(&shown, "Size"), r"CX22.*2 vCPU.*4 GB.*40 GB");
    assert_matches_re!(row(&shown, "Region"), r"Nuremberg.*DE");
    assert_eq!(row(&shown, "Estimated price"), "$0.006/h");
    assert_eq!(row(&shown, "Time limit"), "2 h");
    assert_matches_re!(row(&shown, "Worst case"), r"\$0\.012\b");
    assert!(section(&shown, "text").iter().any(|section| section["text"] == "build the engine on Linux"));
    assert!(warns(&shown, "Orquester copies nothing into the box"));
    // What runs is what the card showed.
    let sent = json!({
        "kind": "linux", "provider": "hetzner", "size": "cx22", "region": "nbg1", "lifetimeMinutes": 120, "purposeNote": "build the engine on Linux",
    });
    assert_eq!(w.created(), [sent]);
    {
        let ops = w.ops.borrow();
        let [wait] = &ops[..] else { panic!("one operation") };
        assert_eq!((wait.op, &wait.args), ("waitReady", &json!(["tmp-1", 15 * 60_000])));
        let Some(CallerPrincipal::Agent(agent)) = &wait.principal else { panic!("the operation acts for the calling chat") };
        assert_eq!(agent.thread_id, "me");
    }
    let approval = json!({ "approvalId": "a_1", "kind": "spend", "family": "boxes", "title": "Rent a Linux box", "outcome": "approved" });
    let expected = json!({
        "box_id": "tmp-1", "kind": "linux", "provider": "hetzner", "os": "linux", "arch": "arm64", "hourly_usd": 0.006,
        "deadline": "2026-10-20T02:00:00.000Z",
        "note": "Ready and empty: Orquester copied nothing into it. It bills until destroy_box, its deadline, or this chat closing.",
        "toolApproval": approval,
    });
    assert_eq!(created, expected);
}

/// create_box: a chosen provider, size, region and time limit are checked against the offers and the provider's maximum
#[rt::test]
async fn create_box_checks_the_choice() {
    let w = World::new();
    let create = async |more: Value| w.call("create_box", create_args(more)).await;
    create(json!({ "size": "cx42", "region": "hel1", "lifetime_minutes": 45 })).await.unwrap();
    let sent = json!({
        "kind": "linux", "provider": "hetzner", "size": "cx42", "region": "hel1", "lifetimeMinutes": 45, "purposeNote": "build the engine on Linux",
    });
    assert_eq!(w.created(), [sent]);
    let wrong_region = denied(create(json!({ "size": "cx22", "region": "hel1" })).await, "INVALID_ARGUMENT");
    assert!(wrong_region.contains("nbg1, fsn1"), "{wrong_region}");
    denied(create(json!({ "size": "big" })).await, "INVALID_ARGUMENT");
    let unconnected = denied(create(json!({ "provider": "linode" })).await, "INVALID_ARGUMENT");
    assert!(unconnected.contains("hetzner, vultr"), "{unconnected}");
    w.api.serve("GET", &box_routes::offers("vultr", BoxKind::Linux), 200, with(offers(), json!({ "provider": "vultr" })));
    let over_max = denied(create(json!({ "provider": "vultr", "lifetime_minutes": 300 })).await, "INVALID_ARGUMENT");
    assert!(over_max.contains("at most 240 with Vultr"), "{over_max}");
}

/// create_box: a time limit past a day keeps its minutes on the card
#[rt::test]
async fn create_box_card_keeps_the_minutes_past_a_day() {
    let w = World::new();
    let port = FakeApprovalPort::new();
    w.call_with(w.chat(), &port, "create_box", create_args(json!({ "lifetime_minutes": 1499 }))).await.unwrap();
    let shown = card(&port, 0);
    assert_eq!(row(&shown, "Time limit"), "1 d 59 min");
    assert_matches_re!(row(&shown, "Worst case"), r"if it runs the whole 1 d 59 min$");
    assert_eq!(w.created()[0]["lifetimeMinutes"], 1499);
}

/// create_box: a region whose label names its country already shows it once on the card
#[rt::test]
async fn create_box_names_the_regions_country_once() {
    let w = World::new();
    let port = FakeApprovalPort::new();
    let regions = json!([{ "id": "nbg1", "label": "us-east-nc-nr-1 (USA)", "country": "USA" }]);
    w.api.serve("GET", &box_routes::offers("hetzner", BoxKind::Linux), 200, with(offers(), json!({ "regions": regions })));
    w.call_with(w.chat(), &port, "create_box", create_args(json!({}))).await.unwrap();
    assert_eq!(row(&card(&port, 0), "Region"), "us-east-nc-nr-1 (USA)");
}

/// create_box with no provider for the kind: a clear refusal naming what to set up, and no card
#[rt::test]
async fn create_box_with_no_provider() {
    let w = World::new();
    let port = FakeApprovalPort::new();
    let macos = json!({ "kind": "macos", "purpose": "test on macOS" });
    let message = denied(w.call_with(w.chat(), &port, "create_box", macos).await, "BOX_PROVIDER_NOT_CONFIGURED");
    assert_matches_re!(message, r"Settings › Plugins › Ephemeral AI VMs: Blacksmith");
    assert_matches_re!(message, r"GitHub organisation");
    let windows = json!({ "kind": "windows", "purpose": "test on Windows" });
    let message = denied(w.call_with(w.chat(), &port, "create_box", windows).await, "BOX_CONNECTION_NOT_CONFIGURED");
    assert!(message.contains("Tailscale is not set up"), "{message}");
    let off = World { api: bare(&w.root), ..World::on(w.root.clone()) };
    denied(off.call_with(off.chat(), &port, "create_box", create_args(json!({}))).await, "BOXES_DISABLED");
    assert_eq!(card_count(&port), 0, "no card opens for a box that cannot be rented");
}

/// create_box from an unattended chat: the card still opens and says nobody may be watching
#[rt::test]
async fn create_box_from_an_unattended_chat() {
    let w = World::new();
    let owned = ThreadCaller { workflow_owned: true, runtime_mode: RuntimeMode::ApprovalRequired, ..w.chat() };
    let exchanged = ThreadCaller { exchange: Some(CallerExchange { id: "x1".into(), hop: 1 }), ..w.chat() };
    for (caller, unattended) in [(owned, true), (exchanged, true), (w.chat(), false)] {
        let port = FakeApprovalPort::new();
        World::on(w.root.clone()).call_with(caller, &port, "create_box", create_args(json!({}))).await.unwrap();
        assert_eq!(warns(&card(&port, 0), "runs unattended"), unattended);
    }
}

/// create_box: a box that does not become ready is destroyed (provisioning-failed); a cancelled wait destroys it (agent)
#[rt::test]
async fn create_box_destroys_what_is_not_ready() {
    let failing = World::new();
    failing.ready.replace(Some(Err(DaemonRefusal::new("BOX_NOT_READY", "The box was not ready within 15 minutes."))));
    let message = denied(failing.call("create_box", create_args(json!({}))).await, "BOX_NOT_READY");
    assert!(message.contains("was destroyed"), "{message}");
    let destroyed = |reason: &str| json!([temporary_box_routes::box_("tmp-1"), { "reason": reason }]);
    assert_eq!(failing.deleted(), [destroyed("provisioning-failed")]);

    let cancelling = World::on(failing.root.clone());
    let controller = AbortController::new();
    let aborting = controller.clone();
    cancelling.api.optional.borrow_mut().box_wait_ready = Some(Rc::new(move |_, _, _| {
        aborting.abort();
        Box::pin(async { Ok(Err(DaemonRefusal::new("CANCELLED", "The wait was cancelled."))) })
    }));
    let running = cancelling.start(cancelling.chat(), FakeApprovalPort::new(), controller.signal(), "create_box", create_args(json!({})));
    denied(running.await, "CANCELLED");
    assert_eq!(cancelling.deleted(), [destroyed("agent")]);
}

// The card through the real approval-card registry

/// The boxes' manual clock, as the registry's.
struct ApprovalClock(Rc<ManualClock>);
impl ToolApprovalClock for ApprovalClock {
    fn now(&self) -> i64 {
        self.0.now()
    }
    fn set_timer(&self, f: Box<dyn FnOnce()>, ms: i64) -> ToolApprovalTimer {
        self.0.set_timer(f, ms)
    }
    fn clear_timer(&self, handle: &ToolApprovalTimer) {
        self.0.clear_timer(handle);
    }
}
/// A port that opens every card in the registry.
struct RegistryPort(Rc<ToolApprovalRegistry>);
#[async_trait(?Send)]
impl ApprovalPort for RegistryPort {
    async fn find_grant(&self, _: &GrantQuery) -> rt::Result<Option<Grant>> {
        Ok(None)
    }
    async fn request(&self, card: ApprovalRequest, signal: AbortSignal) -> rt::Result<ApprovalOutcome> {
        let input = ToolApprovalOpenInput {
            thread_id: card.thread_id,
            tool: card.tool,
            kind: card.kind,
            family: card.family,
            title: card.title,
            scope: card.scope,
            reason: None,
            sections: card.sections,
            secret_fields: card.secret_fields,
            grant_options: card.grant_options,
            remember_option: None,
        };
        self.0.open(input, signal, ToolApprovalHooks::default()).await
    }
    async fn record_workflow_in_grant(&self, _: WorkflowInGrant) -> rt::Result<()> {
        Ok(())
    }
}
struct Harness {
    registry: Rc<ToolApprovalRegistry>,
    clock: Rc<ManualClock>,
    /// The id of the card opened.
    card: Promise<String>,
    controller: AbortController,
}
impl Harness {
    fn new() -> Self {
        let clock = ManualClock::new();
        let opened = Deferred::new();
        let card = opened.promise();
        let options = ToolApprovalRegistryOptions {
            log: Some(Rc::new(|_| {})),
            clock: Some(Rc::new(ApprovalClock(clock.clone()))),
            ..ToolApprovalRegistryOptions::new(move |event| {
                if let Some(card) = event.opened {
                    opened.resolve(card.approval_id);
                }
            })
        };
        Self { registry: ToolApprovalRegistry::new(options), clock, card, controller: AbortController::new() }
    }
    fn create(&self, w: &World, caller: ThreadCaller) -> Promise<Outcome> {
        w.start(caller, Rc::new(RegistryPort(self.registry.clone())), self.controller.signal(), "create_box", create_args(json!({})))
    }
}

/// the card in the registry: approve rents, deny refuses with the owner's words, expiry times out, abort cancels
#[rt::test]
async fn the_card_in_the_registry() {
    // Approve.
    let (h, w) = (Harness::new(), World::new());
    let running = h.create(&w, w.chat());
    let id = h.card.clone().await;
    let summary = &h.registry.list("me")[0];
    assert_eq!(summary.kind, ApprovalKind::Spend);
    assert_matches_re!(summary.title, r"Linux");
    assert_eq!(summary.grant_options, []);
    assert!(w.created().is_empty(), "nothing is rented while the card waits");
    let answer = h.registry.answer("me", &id, &json!({ "decision": "approve" })).await;
    assert!(answer.is_ok(), "{answer:?}");
    running.await.unwrap();
    assert_eq!(w.created().len(), 1);

    // Deny with a reason.
    let (h, w) = (Harness::new(), World::on(w.root.clone()));
    let running = h.create(&w, w.chat());
    let id = h.card.clone().await;
    let _ = h.registry.answer("me", &id, &json!({ "decision": "deny", "reason": "use the host" })).await;
    let message = denied(running.await, "APPROVAL_DENIED");
    assert!(message.contains("use the host"), "{message}");
    assert!(w.created().is_empty());

    // Nobody answers within 30 minutes.
    let (h, w) = (Harness::new(), World::on(w.root.clone()));
    let running = h.create(&w, w.chat());
    h.card.clone().await;
    h.clock.advance(30 * 60_000 - 1);
    assert_eq!(h.registry.list("me").len(), 1, "the card remains available until its 30-minute deadline");
    h.clock.advance(1);
    denied(running.await, "APPROVAL_TIMEOUT");
    assert!(w.created().is_empty());

    // The call is aborted while the card waits.
    let (h, w) = (Harness::new(), World::on(w.root.clone()));
    let running = h.create(&w, w.chat());
    h.card.clone().await;
    h.controller.abort();
    denied(running.await, "CANCELLED");
    assert!(w.created().is_empty());
    assert_eq!(h.registry.list("me").len(), 0, "the card closed");

    // Planning never opens a rental card or rents a machine.
    let (h, w) = (Harness::new(), World::on(w.root.clone()));
    let running = h.create(&w, w.planning());
    let (ended, card) = (running.clone(), h.card.clone());
    rt::promise::race([rt::spawn(async move { drop(ended.await) }), rt::spawn(async move { drop(card.await) })]).await;
    assert_eq!(h.registry.list("me").len(), 0);
    assert!(w.created().is_empty());
    denied(running.await, "PERMISSION_DENIED");
}

// The operation tools

/// list_boxes and destroy_box go through the temporary-box routes
#[rt::test]
async fn list_and_destroy() {
    let w = World::new();
    let listed = w.call("list_boxes", json!({})).await.unwrap();
    let listed = &listed["boxes"][0];
    assert_eq!((&listed["box_id"], &listed["estimated_cost_usd"]), (&json!("tmp-1"), &json!(0.01)));
    let destroy = |id: &str| json!({ "box_id": id });
    assert_eq!(w.call("destroy_box", destroy("tmp-1")).await.unwrap()["state"], "destroyed");
    assert_eq!(w.deleted(), [json!([temporary_box_routes::box_("tmp-1"), { "reason": "agent" }])]);
    // A refused route passes its code through.
    let refusal = json!({ "code": "BOX_NOT_FOUND", "message": "No temporary box of this chat has that id." });
    w.api.serve("DELETE", &format!("{}/*", temporary_box_routes::LIST), 404, refusal);
    denied(w.call("destroy_box", destroy("theirs")).await, "BOX_NOT_FOUND");
    // Stopping spend works while planning.
    let planning = World::on(w.root.clone());
    planning.call_as(planning.planning(), "destroy_box", destroy("tmp-1")).await.unwrap();
}

/// box_exec: defaults, the result's tails and counts, background jobs, and box_exec_output
#[rt::test]
async fn exec_and_its_output() {
    let w = World::new();
    let fg = w.call("box_exec", json!({ "box_id": "tmp-1", "command": "make" })).await.unwrap();
    assert_eq!(w.last_op(), json!(["tmp-1", { "command": "make", "timeoutSeconds": 600, "background": false }]));
    assert_eq!((&fg["stdout"], &fg["stdout_bytes"], &fg["stdout_truncated"]), (&json!("tail"), &json!(90_000), &json!(true)));
    assert_matches_re!(text_of(&fg, "note"), r"box_download");
    let args = json!({ "box_id": "tmp-1", "command": "make -j8", "background": true, "shell": "sh", "cwd": "/src" });
    assert_eq!(w.call("box_exec", args).await.unwrap()["job_id"], "job-1");
    let request = json!({ "command": "make -j8", "shell": "sh", "cwd": "/src", "timeoutSeconds": 600, "background": true });
    assert_eq!(w.last_op(), json!(["tmp-1", request]));
    let out = w.call("box_exec_output", json!({ "box_id": "tmp-1", "job_id": "job-1", "wait_seconds": 30 })).await.unwrap();
    assert_eq!((&out["output"], &out["running"]), (&json!("done\n"), &json!(false)));
    assert_eq!(w.last_op(), json!(["tmp-1", "job-1", 30_000]));
    for op in w.ops.borrow().iter() {
        let Some(CallerPrincipal::Agent(agent)) = &op.principal else { panic!("{}", op.op) };
        assert_eq!(agent.thread_id, "me", "{}", op.op);
    }
}

/// box_upload / box_download: relative host paths from the chat's cwd; refusals pass through; a chat with no project is refused
#[rt::test]
async fn transfers() {
    let w = World::new();
    let up = w.call("box_upload", json!({ "box_id": "tmp-1", "local_path": "bundle.git", "remote_path": "repo.git" })).await.unwrap();
    let request = json!({ "localPath": format!("{}/sub/bundle.git", w.project()), "remotePath": "repo.git" });
    assert_eq!(w.last_op(), json!(["tmp-1", request]));
    assert_eq!(up["remote_path"], "/root/repo.git");
    let down = json!({ "box_id": "tmp-1", "remote_path": "out", "local_path": format!("{}/out", w.project()) });
    denied(w.call("box_download", down).await, "ALREADY_EXISTS");
    let homeless = ThreadCaller { project_path: String::new(), workspace: String::new(), cwd: "/tmp".into(), ..w.chat() };
    let args = json!({ "box_id": "tmp-1", "local_path": "a", "remote_path": "b" });
    denied(w.call_as(homeless, "box_upload", args).await, "NO_PROJECT");
}

/// box_upload / box_download from a chat in a Windows box: C:\orq\… and backslash-relative local paths are its project's host paths; another
/// drive is refused
#[rt::test]
async fn transfers_from_a_windows_box() {
    let w = World::new();
    let paths = box_path_map_for(BoxOs::Win32);
    let in_box = || ThreadCaller { box_paths: Some(paths.clone()), ..w.chat() };
    let args = |local: &str| json!({ "box_id": "tmp-1", "local_path": local, "remote_path": "out" });
    let local = |w: &World| text_of(&w.last_op()[1], "localPath");
    let artifact = format!("{}/build/out.zip", w.project());
    w.call_as(in_box(), "box_upload", args(&host_to_box_path(&paths, &artifact).unwrap())).await.unwrap();
    assert_eq!(local(&w), artifact);
    let _ = w.call_as(in_box(), "box_download", args("build\\out.zip")).await;
    assert_eq!(local(&w), format!("{}/sub/build/out.zip", w.project()));
    let count = w.ops.borrow().len();
    denied(w.call_as(in_box(), "box_upload", args("D:\\build\\out.zip")).await, "PERMISSION_DENIED");
    assert_eq!(w.ops.borrow().len(), count, "refused before the daemon is asked");
    // A chat on the host: a backslash is part of the file's name, as it always was.
    let _ = w.call("box_upload", args("build\\out.zip")).await;
    assert_eq!(local(&w), format!("{}/sub/build\\out.zip", w.project()));
}

/// box_upload / box_download claim local_path: outside every project refused, another project a card below Full access
#[rt::test]
async fn transfers_claim_the_local_path() {
    let root = Rc::new(Root::new("mcp-boxes-", &["acme/game/sub", "acme/other"]));
    for tool in ["box_download", "box_upload"] {
        let w = World::on(root.clone());
        let ops = w.ops.clone();
        w.api.optional.borrow_mut().box_download = Some(Rc::new(move |box_id, request, opts| {
            record(&ops, "download", json!([box_id, request]), opts);
            let moved = BoxTransferResult { kind: BoxTransferKind::File, bytes: 3, local_path: request.local_path, remote_path: request.remote_path };
            Box::pin(async { Ok(Ok(moved)) })
        }));
        let args = |local: &str| json!({ "box_id": "tmp-1", "remote_path": "out", "local_path": local });
        denied(w.call(tool, args(&root.join("loose.txt"))).await, "PERMISSION_DENIED");
        assert_eq!(w.ops.borrow().len(), 0, "refused before the daemon is asked");

        let port = FakeApprovalPort::answering(ApprovalOutcome::Denied { approval_id: String::new(), reason: Some("no".into()) });
        let auto = ThreadCaller { runtime_mode: RuntimeMode::Auto, ..w.chat() };
        let elsewhere = w.call_with(auto, &port, tool, args(&root.join("acme/other/.git/config"))).await;
        assert_eq!(card_count(&port), 1, "{tool}: a card for another project's path");
        assert_eq!(card(&port, 0).family, ApprovalFamily::CrossProject);
        assert_eq!(w.ops.borrow().len(), 0);
        assert!(elsewhere.is_err(), "{tool}");

        // In its own project the call goes on to the daemon (which owns the .git refusal).
        let own = FakeApprovalPort::new();
        let supervised = ThreadCaller { runtime_mode: RuntimeMode::ApprovalRequired, ..w.chat() };
        let _ = w.call_with(supervised, &own, tool, args("artifact.bin")).await;
        assert_eq!(card_count(&own), 0);
        assert_eq!(w.ops.borrow().len(), 1);
    }
}

/// box_forward_port returns the host loopback URL; without the box backend every operation is BOXES_DISABLED
#[rt::test]
async fn forward_port() {
    let w = World::new();
    let forward = w.call("box_forward_port", json!({ "box_id": "tmp-1", "port": 5173 })).await.unwrap();
    assert_eq!((&forward["url"], &forward["box_port"]), (&json!("http://127.0.0.1:41234/"), &json!(5173)));
    let off = World { api: bare(&w.root), ..World::on(w.root.clone()) };
    for (name, args) in [
        ("box_exec", json!({ "box_id": "b", "command": "ls" })),
        ("box_exec_output", json!({ "box_id": "b", "job_id": "j" })),
        ("box_upload", json!({ "box_id": "b", "local_path": "a", "remote_path": "b" })),
        ("box_download", json!({ "box_id": "b", "local_path": "a", "remote_path": "b" })),
        ("box_forward_port", json!({ "box_id": "b", "port": 80 })),
    ] {
        denied(off.call(name, args).await, "BOXES_DISABLED");
    }
}

/// box_forward_port in a box project: url is the project box's, browser_url the host Browser tab's
#[rt::test]
async fn forward_port_in_a_box_project() {
    let w = World::new();
    w.api.optional.borrow_mut().box_forward_port = Some(Rc::new(|_, port, _| {
        let forward = BoxForwardResult {
            url: "http://127.0.0.1:21000/".into(),
            browser_url: Some("http://127.0.0.1:41234/".into()),
            host_port: Some(41234),
            box_port: port,
            project_box_port: Some(21000),
        };
        Box::pin(async { Ok(Ok(forward)) })
    }));
    let forward = w.call("box_forward_port", json!({ "box_id": "tmp-1", "port": 5173 })).await.unwrap();
    assert_eq!(forward["url"], "http://127.0.0.1:21000/");
    assert_eq!(forward["browser_url"], "http://127.0.0.1:41234/");
    assert_eq!(forward["project_box_port"], 21000);
}

/// One of the owner's own machines, as an offer.
fn machine(label: &str) -> Value {
    json!({ "id": "m4c0ffee1234", "label": label, "vcpu": 0, "ramGb": 0, "diskGb": null, "gpu": null, "hourlyUsd": 0, "regions": [] })
}
/// Offers it for `kind`, with the kinds' providers.
fn serve_machine(w: &World, kind: BoxKind, kind_providers: Value, machine: &Value) {
    let kinds = json!({ "kind": kind, "providers": kind_providers, "fromHourlyUsd": 0, "maxLifetimeMinutes": null, "unavailableReason": null });
    let region = json!({ "id": "own", "label": "Your machine", "country": null });
    let offered = with(offers(), json!({ "provider": "byo", "kind": kind, "sizes": [machine], "regions": [region] }));
    w.api
        .serve("GET", box_routes::KINDS, 200, json!({ "kinds": [kinds] }))
        .serve("GET", box_routes::PROVIDERS, 200, providers(byo(&["linux", "macos"])))
        .serve("GET", &box_routes::offers("byo", kind), 200, offered);
}
fn lent(kind: &str, purpose: &str) -> Value {
    json!({ "kind": kind, "provider": "byo", "size": "m4c0ffee1234", "region": "own", "lifetimeMinutes": 120, "purposeNote": purpose })
}

/// create_box on one of the owner's own machines: a 'Use your machine' card (free, names the machine), pinned to that machine
#[rt::test]
async fn create_box_on_an_own_machine() {
    let w = World::new();
    let label = "Mac mini (macOS, arm64)";
    serve_machine(&w, BoxKind::Macos, json!(["blacksmith", "byo"]), &machine(label));
    let port = FakeApprovalPort::new();
    let args = json!({ "kind": "macos", "provider": "byo", "purpose": "run the iOS tests" });
    w.call_with(w.chat(), &port, "create_box", args).await.unwrap();
    let shown = card(&port, 0);
    assert_eq!(shown.kind, ApprovalKind::Spend, "the same never-grantable family as a rental");
    assert_eq!(shown.grant_options, []);
    assert!(shown.title.contains(label), "approval names the actual machine");
    let values = rows(&shown);
    assert!(values.iter().any(|row| row["value"] == label));
    assert!(values.iter().any(|row| rt::re!("free", "i").test(&text_of(row, "value"))), "owned machines do not incur rental charges");
    assert!(warnings(&shown).iter().any(|text| text.contains(label) && rt::re!("command|execute|code", "i").test(text)));
    assert_eq!(w.created(), [lent("macos", "run the iOS tests")]);
}

/// create_box on the owner's machine follows its policy: Free use with Commands and SSH on lends it without a card; Ask first, or SSH off,
/// shows the card
#[rt::test]
async fn create_box_follows_the_machines_policy() {
    let label = "jasper (Linux, x86_64)";
    let root = Rc::new(Root::new("mcp-boxes-", &["acme/game/sub"]));
    for (visibility, commands, cards) in [("free", true, 0), ("ask", true, 1), ("free", false, 1)] {
        let w = World::on(root.clone());
        serve_machine(&w, BoxKind::Linux, json!(["hetzner", "byo"]), &machine(label));
        let capabilities = json!({ "devices": false, "commands": commands, "chats": true });
        let listed = json!({ "id": "ts:nJASPER", "boxId": "m4c0ffee1234", "visibility": visibility, "capabilities": capabilities });
        w.api.serve("GET", machine_routes::LIST, 200, json!({ "machines": [listed], "problems": [] }));
        let port = FakeApprovalPort::new();
        w.call_with(w.chat(), &port, "create_box", create_args(json!({ "provider": "byo" }))).await.unwrap();
        assert_eq!(card_count(&port), cards, "{visibility}, commands {commands}: the \"Use your machine\" card");
        assert!(port.cards.borrow().iter().all(|card| card.title.contains(label)));
        assert_eq!(w.created(), [lent("linux", "build the engine on Linux")]);
    }
}

/// create_box with provider byo when none of the owner's machines is free: a refusal saying so, and no card
#[rt::test]
async fn create_box_with_no_free_machine() {
    let w = World::new();
    w.api.serve("GET", box_routes::PROVIDERS, 200, providers(byo(&["linux"]))).serve(
        "GET",
        &box_routes::offers("byo", BoxKind::Linux),
        200,
        with(offers(), json!({ "provider": "byo" })),
    );
    let port = FakeApprovalPort::new();
    let outcome = w.call_with(w.chat(), &port, "create_box", create_args(json!({ "provider": "byo" }))).await;
    assert_eq!(card_count(&port), 0);
    denied(outcome, "BOX_NOT_READY");

    let machine = |name: &str, os: &str, block: &str| json!({ "id": name, "name": name, "os": os, "state": "ready", "createBoxBlock": block });
    let machines = [
        machine("jasper", "linux", "kept for device simulators"),
        machine("minipc", "linux", "in use by a chat or a project"),
        machine("studio", "macos", "not connected"),
    ];
    w.api.serve("GET", machine_routes::LIST, 200, json!({ "machines": machines, "problems": [] }));
    let none = json!({ "kind": "linux", "providers": [], "fromHourlyUsd": null, "maxLifetimeMinutes": null, "unavailableReason": null });
    w.api.serve("GET", box_routes::KINDS, 200, json!({ "kinds": [none] }));
    let named = w.call_with(w.chat(), &port, "create_box", create_args(json!({ "provider": "byo" }))).await;
    let message = denied(named, "BOX_NOT_READY");
    assert_matches_re!(message, r"jasper is kept for device simulators; minipc is in use by a chat or a project\. Ask the owner\.$");
}

// Lending accounts

const LEND: &str = "box_lend_accounts";
fn lend_args() -> Value {
    json!({ "claude": ["ada"], "codex": ["bob"], "purpose": "run the paid eval" })
}
fn preview() -> Value {
    json!({
        "accounts": [
            {
                "accountId": "acct-claude", "agent": "claude", "label": "ada@acme.dev", "tokenExpiresAt": "2026-11-03T19:40:00.000Z",
                "alreadyLent": false,
            },
            {
                "accountId": "acct-codex", "agent": "codex", "label": "bob@acme.dev", "tokenExpiresAt": "2026-11-13T08:00:00.000Z",
                "alreadyLent": false,
            },
        ],
        "minutes": 90, "expiresAt": "2026-11-03T21:40:00.000Z", "boxLabel": "Hetzner · 8 vCPU",
    })
}
fn lend(over: Value) -> Value {
    let lend = json!({
        "boxId": "tmp-1", "id": "lend-1", "accountId": "acct-claude", "agent": "claude", "label": "ada@acme.dev", "threadId": "me",
        "purposeNote": "run the paid eval", "createdAt": "2026-11-03T17:40:00.000Z", "expiresAt": "2026-11-03T21:40:00.000Z",
        "tokenExpiresAt": "2026-11-03T19:40:00.000Z", "status": "active", "statusMessage": null,
        "home": "/var/lib/orquester/daemon/agent-accounts/claude/acct-claude/home",
    });
    with(lend, over)
}
/// The lend routes on `box_id`: what is previewed and what is posted.
#[derive(Clone, Default)]
struct Lends {
    previews: Rc<RefCell<Vec<Value>>>,
    posted: Rc<RefCell<Vec<Value>>>,
}
fn serve_lends(w: &World, box_id: &str, preview: Value) -> Lends {
    let lends = Lends::default();
    let (previews, posted) = (lends.previews.clone(), lends.posted.clone());
    let on = box_id.to_owned();
    w.api
        .serve_fn("POST", &account_lend_routes::preview(box_id), move |call| {
            previews.borrow_mut().push(call.body.clone().unwrap());
            reply(200, &preview)
        })
        .serve_fn("POST", &account_lend_routes::box_(box_id), move |call| {
            posted.borrow_mut().push(call.body.clone().unwrap());
            reply(200, json!({ "boxId": on, "appdir": "/var/lib/orquester", "lent": [lend(json!({}))] }))
        });
    lends
}

/// box_lend_accounts run refuses without whole approved pins, and posts exactly the pins whatever the arguments say
#[rt::test]
async fn lend_runs_only_the_approved_pins() {
    let w = World::new();
    let lends = serve_lends(&w, "pinned-box", preview());
    let tool = boxes_family().iter().find(|tool| tool.name == LEND).unwrap().clone();
    let args = with(lend_args(), json!({ "claude": ["someone-else"], "minutes": 1440, "box_id": "another-box" }));
    let run = async |pins: Option<&[(&str, &str)]>| {
        let base = ScopeContext {
            api: w.api.clone() as Rc<dyn DaemonApi>,
            signal: AbortSignal::never(),
            now: Rc::new(rt::time::now_ms),
            caller: w.chat().into(),
        };
        let mut ctx = CallContext::new(base, CallTurn::external());
        ctx.approval = pins.map(|pins| CallApproval {
            outcome: CallApprovalOutcome::Approved,
            approval_id: Some("a_1".into()),
            grant_id: None,
            secrets: None,
            remember: false,
            pins: Some(pins.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()),
        });
        tool.run(args.as_object().unwrap().clone(), ctx).await
    };
    let accounts = r#"[{"agent":"claude","accountId":"acct-claude"}]"#;
    let on = ("boxId", "pinned-box");
    for pins in [
        None,
        Some(&[][..]),
        Some(&[on, ("accounts", accounts), ("minutes", "soon")]),
        Some(&[on, ("accounts", "[]"), ("minutes", "90")]),
        Some(&[on, ("accounts", r#"[{"agent":"grok","accountId":"x"}]"#), ("minutes", "90")]),
    ] {
        let error = run(pins).await.err().unwrap_or_else(|| panic!("{pins:?}"));
        assert_eq!(error.code(), Some("PERMISSION_DENIED"), "{pins:?}");
    }
    assert!(lends.posted.borrow().is_empty());
    run(Some(&[on, ("accounts", accounts), ("minutes", "90")])).await.unwrap();
    let posted = json!({ "accounts": [{ "agent": "claude", "accountId": "acct-claude" }], "minutes": 90, "purposeNote": "run the paid eval" });
    assert_eq!(*lends.posted.borrow(), [posted]);
}

/// box_lend_accounts in full access opens a spend card naming every account and warning that tokens are readable; approving lends what the
/// preview resolved
#[rt::test]
async fn lend_card() {
    let w = World::new();
    let lends = serve_lends(&w, "tmp-1", preview());
    let port = FakeApprovalPort::new();
    let answer = w.call_with(w.chat(), &port, LEND, with(lend_args(), json!({ "minutes": 1440 }))).await.unwrap();
    let shown = card(&port, 0);
    assert_eq!((shown.kind, shown.family), (ApprovalKind::Spend, ApprovalFamily::Accounts));
    assert_eq!(shown.grant_options, []);
    assert_eq!(port.grant_queries.borrow().len(), 0, "no grant is ever looked for");
    for account in ["ada@acme.dev", "bob@acme.dev"] {
        row(&shown, account);
    }
    assert!(section(&shown, "text").iter().any(|section| section["text"] == "run the paid eval"));
    assert!(warns(&shown, "can read these logins"));
    assert!(warns(&shown, "Codex tokens last about 10 days"));
    // The real end is counted from approval, so the card promises no clock time.
    assert!(!rows(&shown).iter().any(|row| row["label"] == "Ends at"));
    assert_matches_re!(row(&shown, "Time limit"), r"^1 h 30 min from approval, at most until");
    assert_eq!(*lends.previews.borrow(), [json!({ "claude": ["ada"], "codex": ["bob"], "minutes": 1440 })]);
    // The clamped minutes and the resolved ids, not the arguments.
    let accounts = json!([{ "agent": "claude", "accountId": "acct-claude" }, { "agent": "codex", "accountId": "acct-codex" }]);
    assert_eq!(*lends.posted.borrow(), [json!({ "accounts": accounts, "minutes": 90, "purposeNote": "run the paid eval" })]);
    assert_eq!(answer["appdir"], "/var/lib/orquester");
    assert_eq!(pluck(&answer["accounts"], "id"), ["acct-claude"]);

    let w = World::on(w.root.clone());
    serve_lends(&w, "tmp-1", with(preview(), json!({ "accounts": [preview()["accounts"][0]] })));
    let claude_only = FakeApprovalPort::new();
    let owned = ThreadCaller { workflow_owned: true, ..w.chat() };
    let _ = w.call_with(owned, &claude_only, LEND, json!({ "claude": ["ada"], "purpose": "p" })).await;
    let shown = card(&claude_only, 0);
    assert!(!warns(&shown, "Codex"));
    assert!(warns(&shown, "unattended"));
}

/// box_lend_accounts: planning says it lends quota, naming no account is refused, and a denied card lends nothing
#[rt::test]
async fn lend_refusals() {
    let w = World::new();
    let lends = serve_lends(&w, "tmp-1", preview());
    assert_matches_re!(denied(w.call_as(w.planning(), LEND, lend_args()).await, "PERMISSION_DENIED"), r"quota");
    denied(w.call(LEND, json!({ "claude": [], "purpose": "p" })).await, "INVALID_ARGUMENT");
    let too_many = json!({ "claude": ["a", "b", "c", "d"], "codex": ["e", "f", "g"], "purpose": "p" });
    denied(w.call(LEND, too_many).await, "INVALID_ARGUMENT");
    assert!(lends.previews.borrow().is_empty());
    let port = FakeApprovalPort::answering(ApprovalOutcome::Denied { approval_id: String::new(), reason: None });
    assert!(w.call_with(w.chat(), &port, LEND, lend_args()).await.is_err());
    assert!(lends.posted.borrow().is_empty());
}

/// box_lend_accounts' default box: the VM the chat runs in, else its only live temporary box, else LEND_NO_BOX with the fix
#[rt::test]
async fn lend_default_box() {
    let in_project = World::new();
    let lends = serve_lends(&in_project, "project-box", preview());
    let caller = ThreadCaller { project_box_id: Some("project-box".into()), ..in_project.chat() };
    in_project.call_as(caller, LEND, lend_args()).await.unwrap();
    assert_eq!(lends.posted.borrow().len(), 1);

    let one = World::on(in_project.root.clone());
    let lends = serve_lends(&one, "tmp-2", preview());
    one.serve_boxes(&[destroyed("old"), temporary("tmp-2")]);
    one.call(LEND, lend_args()).await.unwrap();
    assert_eq!(lends.posted.borrow().len(), 1);

    let none = World::on(in_project.root.clone());
    none.serve_boxes(&[destroyed("old")]);
    let message = denied(none.call(LEND, lend_args()).await, "LEND_NO_BOX");
    assert!(message.contains("create_box"), "{message}");

    let several = World::on(in_project.root.clone());
    several.serve_boxes(&[temporary("tmp-a"), temporary("tmp-b")]);
    let message = denied(several.call(LEND, lend_args()).await, "LEND_NO_BOX");
    assert!(message.contains("box_id"), "{message}");
}

/// box_lend_accounts: a refusal passes through with its fix, from the preview (no card) and from the lend itself
#[rt::test]
async fn lend_refusals_pass_through() {
    let message = "No Claude account \"ada\". Known: grace@acme.dev.";
    let w = World::new();
    w.api.serve("POST", &account_lend_routes::preview("tmp-1"), 404, json!({ "code": "ACCOUNT_NOT_FOUND", "message": message }));
    let port = FakeApprovalPort::new();
    assert_eq!(denied(w.call_with(w.chat(), &port, LEND, lend_args()).await, "ACCOUNT_NOT_FOUND"), message);
    assert_eq!(card_count(&port), 0);

    let late = World::on(w.root.clone());
    serve_lends(&late, "tmp-1", preview());
    let away = json!({ "code": "BOX_NOT_READY", "message": "The VM is not connected." });
    late.api.serve("POST", &account_lend_routes::box_("tmp-1"), 409, away);
    assert_eq!(denied(late.call(LEND, lend_args()).await, "BOX_NOT_READY"), "The VM is not connected.");
}

/// list_boxes shows an owner's machine lent to this chat only while the daemon lists that machine to it (never a Hidden one)
#[rt::test]
async fn list_boxes_hides_a_hidden_machine() {
    let w = World::new();
    let mine = box_summary(|summary| {
        summary.id = "byo-jasper".into();
        summary.provider = BoxProviderId::Byo;
        summary.thread_id = Some("me".into());
    });
    w.serve_boxes(&[temporary("tmp-1"), mine]);
    w.api.serve("GET", machine_routes::LIST, 200, json!({ "machines": [], "problems": [] }));
    assert_eq!(pluck(&w.call("list_boxes", json!({})).await.unwrap()["boxes"], "box_id"), ["tmp-1"]);
    let machine = json!({ "id": "ts:nJASPER", "boxId": "byo-jasper" });
    w.api.serve("GET", machine_routes::LIST, 200, json!({ "machines": [machine], "problems": [] }));
    assert_eq!(pluck(&w.call("list_boxes", json!({})).await.unwrap()["boxes"], "box_id"), ["tmp-1", "byo-jasper"]);
}

/// list_boxes carries this chat's lends on every VM, project VMs included
#[rt::test]
async fn list_boxes_carries_the_lends() {
    let w = World::new();
    let failing = lend(json!({ "boxId": "project-box", "status": "renewal-failing", "statusMessage": "Retrying." }));
    w.api.serve("GET", account_lend_routes::ALL, 200, json!({ "lends": [failing] }));
    let listed = w.call("list_boxes", json!({})).await.unwrap();
    let row = &listed["lent_accounts"][0];
    let shown = ["box_id", "id", "status", "lent_until"].map(|key| row[key].clone());
    assert_eq!(json!(shown), json!(["project-box", "acct-claude", "renewal-failing", "2026-11-03T21:40:00.000Z"]));
}

/// list_boxes while no box can be rented still answers with the chat's lends; a lend read that fails still fails
#[rt::test]
async fn list_boxes_while_disabled() {
    let w = World::new();
    w.api
        .serve("GET", temporary_box_routes::LIST, 503, json!({ "code": "BOXES_DISABLED", "message": "Temporary boxes are not available." }))
        .serve("GET", account_lend_routes::ALL, 200, json!({ "lends": [lend(json!({ "boxId": "project-box" }))] }));
    let listed = w.call("list_boxes", json!({})).await.unwrap();
    assert_eq!(listed["boxes"], json!([]));
    assert_eq!(list(&listed["lent_accounts"]).len(), 1);
    w.api.serve("GET", temporary_box_routes::LIST, 500, json!({ "code": "INTERNAL", "message": "x" }));
    assert!(w.call("list_boxes", json!({})).await.is_err());
}

/// box_return_accounts ends only this chat's lends on that VM, by name or all, with no card, while planning too
#[rt::test]
async fn return_accounts() {
    let root = Rc::new(Root::new("mcp-boxes-", &["acme/game/sub"]));
    let world = || {
        let w = World::on(root.clone());
        let bob = json!({ "boxId": "project-box", "id": "l2", "agent": "codex", "accountId": "acct-codex", "label": "bob@acme.dev" });
        let lends = json!([lend(json!({ "boxId": "project-box", "id": "l1" })), lend(bob), lend(json!({ "id": "l3" }))]);
        let ended: Rc<RefCell<Vec<String>>> = Rc::default();
        let record = ended.clone();
        w.api.serve("GET", account_lend_routes::ALL, 200, json!({ "lends": lends })).serve_fn("DELETE", "/api/boxes/*", move |call| {
            record.borrow_mut().push(call.path.clone());
            reply(200, json!({ "lends": [] }))
        });
        (w, ended)
    };
    let returned = |id: &str| account_lend_routes::lend("project-box", id);
    let port = FakeApprovalPort::new();
    let (all, ended) = world();
    let caller = ThreadCaller { project_box_id: Some("project-box".into()), ..all.planning() };
    all.call_with(caller, &port, "box_return_accounts", json!({})).await.unwrap();
    assert_eq!(*ended.borrow(), [returned("l1"), returned("l2")]);
    assert_eq!(card_count(&port), 0);

    let (named, ended) = world();
    let one = named.call("box_return_accounts", json!({ "box_id": "project-box", "codex": ["bob", "nobody"] })).await.unwrap();
    assert_eq!(*ended.borrow(), [returned("l2")]);
    assert_eq!(one["not_lent"], json!(["nobody"]));

    // Two VMs and none named as this chat's own: it must say which.
    denied(world().0.call("box_return_accounts", json!({})).await, "LEND_NO_BOX");
}
