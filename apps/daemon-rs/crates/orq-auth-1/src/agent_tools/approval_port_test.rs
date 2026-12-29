//! Port of apps/daemon/src/agent-tools/approval-port.test.ts
use super::*;
use indexmap::IndexMap;
use orq_agent_chat_2::agent_chat::tool_approvals::{ToolApprovalAnswerFailure, ToolApprovalAnswerResult, ToolApprovalClock};
use orq_agent_chat_2::agent_chat::tool_approvals_testing::FakeApprovalClock;
use orq_api_5::api_pkg::{ToolApprovalScope, ToolApprovalScopeProject, WorkflowSessionOwner};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatToolApprovalEventPayload, ThreadLineageRelation, ToolApprovalOutcome};
use orq_contracts_1::mcp::daemon_api_contract::DaemonResponse;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovedOutcome, PendingProject, WorkspaceTarget};
use rt::Promise;
use rt::abort::AbortController;
use rt::fs::MkdirOptions;
use rt::promise::Deferred;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::Cell;
use std::collections::VecDeque;

const PROJECT: &str = "/w/ws/p";

/// The cards opened and not yet taken, and whoever waits for the next one (event-driven, no polling).
#[derive(Default)]
struct Opened {
    ids: RefCell<VecDeque<String>>,
    waiters: RefCell<VecDeque<Deferred<String>>>,
}
impl Opened {
    fn push(&self, id: String) {
        let waiter = self.waiters.borrow_mut().pop_front();
        match waiter {
            Some(waiter) => drop(waiter.resolve(id)),
            None => self.ids.borrow_mut().push_back(id),
        }
    }
    fn next(&self) -> Promise<String> {
        if let Some(id) = self.ids.borrow_mut().pop_front() {
            return Promise::resolved(id);
        }
        let waiter = Deferred::new();
        self.waiters.borrow_mut().push_back(waiter.clone());
        waiter.promise()
    }
}

struct Harness {
    _dir: TempDir,
    registry: Rc<ToolApprovalRegistry>,
    tools: Rc<AgentToolsService>,
    port: Rc<AgentToolsApprovalPort>,
    clock: Rc<FakeApprovalClock>,
    events: Rc<RefCell<Vec<AgentChatToolApprovalEventPayload>>>,
    traits: Rc<RefCell<IndexMap<String, CallerTraits>>>,
    owned: Rc<RefCell<HashSet<String>>>,
    opened: Rc<Opened>,
}

async fn harness() -> Harness {
    harness_with(false).await
}

async fn harness_with(read_only: bool) -> Harness {
    let dir = temp_dir("orq-approval-port-");
    let clock = FakeApprovalClock::new();
    let events: Rc<RefCell<Vec<AgentChatToolApprovalEventPayload>>> = Rc::default();
    let opened: Rc<Opened> = Rc::default();
    let n = Cell::new(0);
    let (publishing, opening) = (events.clone(), opened.clone());
    let registry = ToolApprovalRegistry::new(ToolApprovalRegistryOptions {
        log: Some(Rc::new(|_| {})),
        clock: Some(clock.clone()),
        new_id: Some(Rc::new(move || {
            n.set(n.get() + 1);
            format!("a{}", n.get())
        })),
        ..ToolApprovalRegistryOptions::new(move |event| {
            let id = event.opened.as_ref().map(|card| card.approval_id.clone());
            publishing.borrow_mut().push(event);
            if let Some(id) = id {
                opening.push(id);
            }
        })
    });
    let file = dir.join("agent-tools.json");
    if read_only {
        fs::mkdir(&file, MkdirOptions::default()).await.unwrap();
    }
    let (time, g) = (clock.clone(), Cell::new(0));
    let tools = AgentToolsService::new(AgentToolsServiceOptions {
        file,
        now: Some(Rc::new(move || time.now())),
        new_id: Some(Rc::new(move || {
            g.set(g.get() + 1);
            format!("g{}", g.get())
        })),
        ..Default::default()
    });
    tools.load().await;
    let full = CallerTraits { runtime_mode: Some(RuntimeMode::FullAccess), workflow_owned: false };
    let traits = Rc::new(RefCell::new(IndexMap::from([("t1".to_owned(), full)])));
    let owned: Rc<RefCell<HashSet<String>>> = Rc::default();
    let (reading, owning) = (traits.clone(), owned.clone());
    let port = AgentToolsApprovalPort::new(ApprovalPortDeps {
        registry: registry.clone(),
        tools: tools.clone(),
        caller_traits: Rc::new(move |id| {
            let traits = reading.borrow().get(&id).copied();
            Box::pin(async move { traits })
        }),
        workflow_owned: Rc::new(move |id| owning.borrow().contains(id)),
    });
    Harness { _dir: dir, registry, tools, port, clock, events, traits, owned, opened }
}

impl Harness {
    fn set_mode(&self, mode: Option<RuntimeMode>) {
        self.traits.borrow_mut()["t1"].runtime_mode = mode;
    }
    /// A call waiting on its card.
    fn request(&self, card: ApprovalRequest) -> Promise<Result<ApprovalOutcome>> {
        self.request_with(card, AbortSignal::never())
    }
    fn request_with(&self, card: ApprovalRequest, signal: AbortSignal) -> Promise<Result<ApprovalOutcome>> {
        let port = self.port.clone();
        rt::spawn(async move { port.request(card, signal).await })
    }
    async fn answer(&self, id: &str, body: Value) -> ToolApprovalAnswerResult {
        self.registry.answer("t1", id, &body).await
    }
    /// Answers the next card opened; its id.
    async fn answer_next(&self, body: Value) -> String {
        let id = self.opened.next().await;
        self.answer(&id, body).await.unwrap();
        id
    }
    fn grant_options(&self) -> Vec<Vec<GrantScope>> {
        self.registry.list("t1").into_iter().map(|card| card.grant_options).collect()
    }
    fn grants(&self) -> usize {
        self.tools.settings_view().grants.len()
    }
    async fn found(&self, query: GrantQuery) -> Option<String> {
        self.port.find_grant(&query).await.unwrap().map(|grant| grant.id)
    }
    async fn record(&self, workflow_id: &str, grant_id: &str) {
        let input = WorkflowInGrant {
            thread_id: "t1".into(),
            caller_project_path: PROJECT.into(),
            workflow_id: workflow_id.into(),
            grant_id: grant_id.into(),
        };
        self.port.record_workflow_in_grant(input).await.unwrap();
    }
}

fn project(path: &str) -> ToolApprovalScopeProject {
    ToolApprovalScopeProject { path: path.into(), workspace: "ws".into(), git_account_label: None }
}

fn card() -> ApprovalRequest {
    ApprovalRequest {
        thread_id: "t1".into(),
        caller_project_path: PROJECT.into(),
        tool: "control_desktop".into(),
        kind: ApprovalKind::Admin,
        family: ApprovalFamily::Desktops,
        title: "Claude wants to open a desktop".into(),
        scope: ToolApprovalScope { label: "Project ws/p".into(), projects: Some(vec![project(PROJECT)]) },
        reason: None,
        sections: vec![json::from_value(json!({ "kind": "fields", "rows": [{ "label": "Command", "value": "xterm" }] })).unwrap()],
        secret_fields: vec![],
        grant_options: vec![GrantScope::Chat, GrantScope::Project],
        workflow_id: None,
        target_project_path: None,
        workflow_referenced_prompt: None,
        pending_projects: None,
        workspace_targets: None,
        remember_option: None,
        delivered: None,
    }
}

fn query(family: &str) -> GrantQuery {
    GrantQuery {
        family: family.into(),
        caller_runtime_mode: "full-access".into(),
        thread_id: "t1".into(),
        project_path: PROJECT.into(),
        projects: vec![PROJECT.into()],
        ..Default::default()
    }
}

async fn approved(waiting: Promise<Result<ApprovalOutcome>>) -> ApprovedOutcome {
    match waiting.await.unwrap() {
        ApprovalOutcome::Approved(outcome) => outcome,
        other => panic!("not approved: {other:?}"),
    }
}

async fn committed(outcome: &ApprovedOutcome) -> Option<CommittedGrant> {
    outcome.commit_grant.as_ref().expect("a grant to commit").call().await.unwrap()
}

/// Approved once, with nothing else.
fn once(approval_id: &str) -> ApprovedOutcome {
    ApprovedOutcome { approval_id: approval_id.into(), ..Default::default() }
}

/// approve with a grant: the grant is recorded (by commitGrant, after the call's re-gate) and honoured for the next call while the caller is
/// full-access
#[rt::test]
async fn approve_with_a_grant() {
    let h = harness().await;
    let waiting = h.request(card());
    let id = h.opened.next().await;
    assert_eq!(h.grant_options(), [[GrantScope::Chat, GrantScope::Project]]);
    h.answer(&id, json!({ "decision": "approve", "grant": "chat" })).await.unwrap();
    let outcome = approved(waiting).await;
    assert_eq!(outcome.grant_id.as_deref(), Some("g1"));
    assert_eq!(h.grants(), 0, "the answer alone records nothing");
    assert_eq!(h.found(query("desktops")).await, None);
    let recorded = Some(CommittedGrant { grant_id: "g1".into(), grant_scope: GrantScope::Chat });
    assert_eq!(committed(&outcome).await, recorded);
    assert_eq!(committed(&outcome).await, recorded, "idempotent");
    assert_eq!(h.grants(), 1);
    assert_eq!(h.found(query("desktops")).await.as_deref(), Some("g1"));
    let below = GrantQuery { caller_runtime_mode: "auto".into(), ..query("desktops") };
    assert_eq!(h.found(below).await, None, "honoured only while full-access");
    h.owned.borrow_mut().insert("t1".into());
    assert_eq!(h.found(query("desktops")).await, None, "never for a workflow-owned caller (the port's own look)");
    h.owned.borrow_mut().remove("t1");
    h.tools.revoke_grant("g1").unwrap();
    assert_eq!(h.found(query("desktops")).await, None, "revocation is effective for the next call");
}

/// commitGrant re-checks Full access: a chat that left it after answering gets no grant
#[rt::test]
async fn commit_grant_rechecks_full_access() {
    let h = harness().await;
    let waiting = h.request(card());
    h.answer_next(json!({ "decision": "approve", "grant": "project" })).await;
    let outcome = approved(waiting).await;
    h.set_mode(Some(RuntimeMode::Auto));
    assert_eq!(committed(&outcome).await, None);
    assert_eq!(h.grants(), 0);
    // An approve-once outcome carries no commit_grant.
    let waiting = h.request(card());
    h.answer_next(json!({ "decision": "approve" })).await;
    assert_eq!(approved(waiting).await.commit_grant, None);
}

/// the card's pending temp projects and a workflow-referenced prompt are never grantable, whatever its options say
#[rt::test]
async fn pending_projects_and_referenced_prompts() {
    let h = harness().await;
    let update = || ApprovalRequest {
        tool: "update_workflow".into(),
        family: ApprovalFamily::Workflows,
        workflow_id: Some("wf1".into()),
        grant_options: vec![GrantScope::Chat],
        ..card()
    };
    h.request(update()).detach();
    h.request(ApprovalRequest { pending_projects: Some(vec![PendingProject { workspace: "ws".into() }]), ..update() }).detach();
    h.request(ApprovalRequest { workflow_referenced_prompt: Some(true), ..update() }).detach();
    for _ in 0..3 {
        h.opened.next().await;
    }
    assert_eq!(h.grant_options(), [vec![GrantScope::Chat], vec![], vec![]]);
}

/// workspace-level targets on the card: the port itself offers no grant, whatever the card's options say
#[rt::test]
async fn workspace_targets() {
    let h = harness().await;
    h.request(ApprovalRequest { workspace_targets: Some(vec![WorkspaceTarget { workspace: "ws".into() }]), ..card() }).detach();
    h.request(card()).detach();
    h.opened.next().await;
    h.opened.next().await;
    assert_eq!(h.grant_options(), [vec![], vec![GrantScope::Chat, GrantScope::Project]]);
}

/// grants are never offered to a caller below full-access, nor for cross-project Admin, whatever the card says
#[rt::test]
async fn grants_never_offered() {
    let none: [Vec<GrantScope>; 1] = [vec![]];
    let h = harness().await;
    h.set_mode(Some(RuntimeMode::Auto));
    h.request(card()).detach();
    let id = h.opened.next().await;
    assert_eq!(h.grant_options(), none);
    assert!(h.answer(&id, json!({ "decision": "approve", "grant": "chat" })).await.is_err());
    assert!(h.answer(&id, json!({ "decision": "deny" })).await.is_ok());

    h.set_mode(Some(RuntimeMode::FullAccess));
    let scope = ToolApprovalScope { label: "Two projects".into(), projects: Some(vec![project(PROJECT), project("/w/ws/other")]) };
    h.request(ApprovalRequest { scope, ..card() }).detach();
    h.opened.next().await;
    assert_eq!(h.grant_options(), none, "cross-project Admin: no grant");
    h.registry.cancel_thread("t1");

    h.set_mode(None);
    h.request(card()).detach();
    h.opened.next().await;
    assert_eq!(h.grant_options(), none, "mode unknown: fail closed");
    h.registry.cancel_thread("t1");

    h.set_mode(Some(RuntimeMode::FullAccess));
    let profile = ApprovalRequest {
        family: ApprovalFamily::AgentProfile,
        tool: "edit_agent_profile".into(),
        grant_options: vec![GrantScope::Chat],
        ..card()
    };
    h.request(profile).detach();
    h.opened.next().await;
    assert_eq!(h.grant_options(), none, "agent-profile: never grantable");
}

/// a caller that left full-access while the card was open cannot attach a grant (approve without one still works)
#[rt::test]
async fn a_caller_that_left_full_access() {
    let h = harness().await;
    let waiting = h.request(card());
    let id = h.opened.next().await;
    h.set_mode(Some(RuntimeMode::ApprovalRequired));
    let refused = h.answer(&id, json!({ "decision": "approve", "grant": "project" })).await.unwrap_err();
    assert_eq!((refused.status, refused.message.as_str()), (400, "This chat is no longer in Full access: approve without a grant."));
    h.answer(&id, json!({ "decision": "approve" })).await.unwrap();
    assert_eq!(approved(waiting).await, once(&id));
    assert_eq!(h.grants(), 0);
}

/// The code a call is refused with; no card may open for it.
async fn refused_without_a_card(h: &Harness, card: ApprovalRequest) -> String {
    let request = h.request(card);
    let opened = h.opened.next();
    let raced = rt::promise::race([
        rt::spawn(async move { Some(request.await) }),
        rt::spawn(async move {
            opened.await;
            None
        }),
    ]);
    let error = raced.await.expect("a forbidden call opened an approval card").unwrap_err();
    error.code().unwrap().to_owned()
}

/// workflow-owned callers never get a card: Admin → ADMIN_NOT_AVAILABLE, boundary → PERMISSION_DENIED
#[rt::test]
async fn workflow_owned_callers_never_get_a_card() {
    let h = harness().await;
    h.owned.borrow_mut().insert("t1".into());
    assert_eq!(refused_without_a_card(&h, card()).await, "ADMIN_NOT_AVAILABLE");
    let boundary =
        ApprovalRequest { kind: ApprovalKind::Boundary, family: ApprovalFamily::CrossProject, grant_options: vec![], ..card() };
    assert_eq!(refused_without_a_card(&h, boundary).await, "PERMISSION_DENIED");
    h.owned.borrow_mut().remove("t1");
    h.traits.borrow_mut()["t1"].workflow_owned = true;
    assert_eq!(refused_without_a_card(&h, card()).await, "ADMIN_NOT_AVAILABLE");
    assert!(h.events.borrow().is_empty(), "no card was ever shown");
    assert_eq!(refused_without_a_card(&h, ApprovalRequest { thread_id: "gone".into(), ..card() }).await, "THREAD_NOT_FOUND");
}

/// a spend card (create_box) opens for a workflow-owned chat, offers no grant, and expires as timed_out
#[rt::test]
async fn a_spend_card() {
    let h = harness().await;
    h.owned.borrow_mut().insert("t1".into());
    h.traits.borrow_mut()["t1"].workflow_owned = true;
    let waiting = h.request(ApprovalRequest {
        tool: "create_box".into(),
        kind: ApprovalKind::Spend,
        family: ApprovalFamily::Boxes,
        title: "Rent a Linux box".into(),
        scope: ToolApprovalScope { label: "Billed to your Hetzner account".into(), projects: None },
        ..card()
    });
    h.opened.next().await;
    let summary = h.registry.list("t1").remove(0);
    assert_eq!((summary.kind, summary.family), (ApprovalKind::Spend, ApprovalFamily::Boxes));
    assert!(summary.grant_options.is_empty(), "never grantable, whatever the card asked");
    h.clock.advance(30 * 60 * 1000);
    assert_eq!(waiting.await.unwrap().outcome(), ToolApprovalOutcome::TimedOut);
}

fn workflow_card(workflow_id: Option<&str>) -> ApprovalRequest {
    ApprovalRequest {
        tool: if workflow_id.is_some() { "run_workflow" } else { "create_workflow" }.into(),
        family: ApprovalFamily::Workflows,
        grant_options: vec![GrantScope::Chat],
        workflow_id: workflow_id.map(str::to_owned),
        ..card()
    }
}

/// workflows grants: a create joins the chat's grant and the card says so; approving a run once never widens it
#[rt::test]
async fn workflows_grants() {
    let h = harness().await;
    let run_of = |workflow_id: &str| GrantQuery { workflow_id: Some(workflow_id.into()), ..query("workflows") };

    // No grant yet: a plain create approval joins nothing and the card carries no notice.
    let first = h.request(workflow_card(None));
    let first_id = h.opened.next().await;
    assert!(!json::stringify(&h.registry.list("t1")).contains("'Allow workflows' grant"));
    h.answer(&first_id, json!({ "decision": "approve" })).await.unwrap();
    assert_eq!(approved(first).await, once(&first_id));
    h.record("wf0", "").await;
    assert_eq!(h.grants(), 0, "no grant id: nothing joins, nothing is created");

    // (b) The user chooses grant "chat" on a create: the grant starts empty and the new id is added after the create ran.
    let create = h.request(workflow_card(None));
    h.answer_next(json!({ "decision": "approve", "grant": "chat" })).await;
    let created = approved(create).await;
    let grant_id = created.grant_id.clone().unwrap();
    assert_eq!(committed(&created).await.unwrap().grant_id, grant_id);
    h.record("wf1", &grant_id).await;
    assert_eq!(h.found(run_of("wf1")).await.as_ref(), Some(&grant_id));

    // A plain approve-once of a run of a user-written workflow does NOT join.
    let run = h.request(workflow_card(Some("wf-user")));
    let run_id = h.answer_next(json!({ "decision": "approve" })).await;
    assert_eq!(approved(run).await, once(&run_id));
    assert_eq!(h.found(run_of("wf-user")).await, None);

    // (b) again: grant "chat" chosen on a run card adds that workflow to the existing grant.
    let run = h.request(workflow_card(Some("wf-user")));
    h.answer_next(json!({ "decision": "approve", "grant": "chat" })).await;
    let granted = approved(run).await;
    assert_eq!(h.found(run_of("wf-user")).await, None, "not before commit_grant");
    assert_eq!(committed(&granted).await.unwrap().grant_id, grant_id);
    assert_eq!(h.found(run_of("wf-user")).await.as_ref(), Some(&grant_id));

    // (a) A create while the grant stands: the card says it will join, and the outcome names the grant.
    let joining = h.request(workflow_card(None));
    let joining_id = h.opened.next().await;
    let notice = json::to_value(&h.registry.list("t1")[0])["sections"][0].clone();
    assert_eq!((&notice["kind"], &notice["level"]), (&json!("warning"), &json!("caution")));
    assert!(notice["text"].as_str().unwrap().to_lowercase().contains("grant"));
    h.answer(&joining_id, json!({ "decision": "approve" })).await.unwrap();
    let joined = ApprovedOutcome { grant_id: Some(grant_id.clone()), grant_scope: Some(GrantScope::Chat), ..once(&joining_id) };
    assert_eq!(approved(joining).await, joined);
    h.record("wf2", &grant_id).await;
    assert_eq!(h.found(run_of("wf2")).await.as_ref(), Some(&grant_id));

    // Full access is re-checked at ANSWER time on the join path: left meanwhile → approved, joins nothing.
    let late = h.request(workflow_card(None));
    let late_id = h.opened.next().await;
    h.set_mode(Some(RuntimeMode::Auto));
    h.answer(&late_id, json!({ "decision": "approve" })).await.unwrap();
    assert_eq!(approved(late).await, once(&late_id));
    // …and at record time too.
    h.record("wf3", &grant_id).await;
    h.set_mode(Some(RuntimeMode::FullAccess));
    assert_eq!(h.found(run_of("wf3")).await, None);
}

/// a read-only store: a grant answers 503 AGENT_TOOLS_UNAVAILABLE; approving without a grant works
#[rt::test]
async fn a_read_only_store() {
    let h = harness_with(true).await;
    let waiting = h.request(card());
    let id = h.opened.next().await;
    let ToolApprovalAnswerFailure { status, code, message } =
        h.answer(&id, json!({ "decision": "approve", "grant": "chat" })).await.unwrap_err();
    assert_eq!((status, code), (503, ToolApprovalErrorCode::AgentToolsUnavailable));
    assert!(message.contains("read-only"));
    h.answer(&id, json!({ "decision": "approve" })).await.unwrap();
    approved(waiting).await;
}

/// cancellation reaches the card: the call's signal and the 30-min deadline
#[rt::test]
async fn cancellation_reaches_the_card() {
    let h = harness().await;
    let controller = AbortController::new();
    let waiting = h.request_with(card(), controller.signal());
    h.opened.next().await;
    controller.abort();
    assert_eq!(waiting.await.unwrap().outcome(), ToolApprovalOutcome::Cancelled);
    let expiring = h.request(card());
    h.opened.next().await;
    h.clock.advance(30 * 60 * 1000);
    assert_eq!(expiring.await.unwrap().outcome(), ToolApprovalOutcome::TimedOut);
}

fn child_of(parent: &str, workflow_owned: bool) -> TabLike {
    let lineage = ThreadLineage { parent_thread_id: parent.into(), workflow_owned, ..ThreadLineage::new(parent, ThreadLineageRelation::Delegate, "") };
    TabLike { owner: None, lineage: Some(lineage) }
}

/// traits from the daemon: tab presence, workflow ownership along lineage, the thread head's mode (unknown on a failed read)
#[rt::test]
async fn traits_from_the_daemon() {
    let owner = SessionOwner::Workflow(WorkflowSessionOwner { workflow_id: "w".into(), run_id: "r".into(), node_id: "n".into(), ..Default::default() });
    let tab = |id: &str| {
        Some(match id {
            "root" => TabLike { owner: Some(owner.clone()), lineage: None },
            "marked" => child_of("closed-creator", true),
            "child" => child_of("root", false),
            "grandchild" => child_of("child", false),
            "free" => TabLike::default(),
            "loop-a" => child_of("loop-b", false),
            "loop-b" => child_of("loop-a", false),
            _ => return None,
        })
    };
    assert!(workflow_owned_from_tabs("grandchild", &tab));
    assert!(!workflow_owned_from_tabs("free", &tab));
    assert!(!workflow_owned_from_tabs("loop-a", &tab));
    assert!(workflow_owned_from_tabs("marked", &tab), "the inheritable lineage marker survives its creator's tab closing");
    let fail = Rc::new(Cell::new(false));
    let failing = fail.clone();
    let api = FakeDaemonApi::new().on_fn(DaemonMethod::Get, "/api/sessions/*", move |_| {
        if failing.get() {
            return Err(rt::Error::new("down"));
        }
        // The thread's head (`GET …/head`): its mode is all the traits read, never the snapshot.
        Ok(DaemonResponse { status: 200, body: json!({ "head": { "runtimeMode": "full-access" } }) })
    });
    let serving = api.clone();
    let owned = owner.clone();
    let read = caller_traits_from_daemon(CallerTraitsDeps {
        tab: Rc::new(move |id| match id {
            "root" => Some(TabLike { owner: Some(owned.clone()), lineage: None }),
            "child" => Some(child_of("root", false)),
            "free" => Some(TabLike::default()),
            _ => None,
        }),
        api: Rc::new(move || Some(serving.clone())),
    });
    assert_eq!(read("free".into()).await, Some(CallerTraits { runtime_mode: Some(RuntimeMode::FullAccess), workflow_owned: false }));
    assert_eq!(read("missing".into()).await, None);
    fail.set(true);
    assert_eq!(read("child".into()).await, Some(CallerTraits { runtime_mode: None, workflow_owned: true }));
    let paths: Vec<_> = api.calls.borrow().iter().map(|call| call.path.clone()).collect();
    assert_eq!(paths, [agent_chat_routes::thread_head("free"), agent_chat_routes::thread_head("child")]);
}

/// threadInfo reports the CANONICAL project path, so a symlinked project's grants match the executor's
#[rt::test]
async fn thread_info_is_canonical() {
    let dir = temp_dir("orq-canonical-");
    let real = dir.join("ws/p");
    fs::mkdir(&real, MkdirOptions::RECURSIVE).await.unwrap();
    let link = dir.join("link-p");
    fs::symlink(&real, &link).await.unwrap();
    let canonical = fs::realpath(&real).await.unwrap();
    assert_eq!(canonical_project_path(&link), canonical);
    assert_eq!(canonical_project_path(""), "");
    assert_eq!(canonical_project_path(&format!("{}/missing/../gone", dir.path())), dir.join("gone"));
    let runtime = create_agent_tools_runtime(AgentToolsRuntimeDeps {
        base_dir: dir.path().into(),
        publish: Rc::new(|_, _, _| {}),
        on_approvals_changed: Rc::new(|_| {}),
        tab: Rc::new(move |id| (id == "t1").then(|| AgentToolsTab { project_path: link.clone(), ..Default::default() })),
        agent_of: Rc::new(|_| Some("claude".into())),
        api: Rc::new(|| None),
        project_exists: None,
        logger: Some(console::silent()),
        timeout_ms: None,
    });
    runtime.load().await;
    let input = NewAgentToolGrant {
        family: "desktops".into(),
        scope: GrantScope::Project,
        project_path: canonical.clone(),
        thread_id: "t9".into(),
        target_project_path: None,
        workflow_id: None,
    };
    let grant_id = runtime.tools.add_grant(&input, None).unwrap();
    let info = runtime.thread_info("t1").unwrap();
    assert_eq!(info.project_path, canonical);
    let ids: Vec<_> = runtime.tools.thread_view("t1", &info).grants.into_iter().map(|grant| grant.id).collect();
    assert_eq!(ids, [grant_id]);
    runtime.shutdown().await;
}

/// a chat closed while commitGrant reads its mode leaves no grant behind
#[rt::test]
async fn a_chat_closed_while_its_mode_is_read() {
    let dir = temp_dir("orq-closed-commit-");
    let (open, close_on_read) = (Rc::new(Cell::new(true)), Rc::new(Cell::new(false)));
    let opened: Rc<Opened> = Rc::default();
    let closing: Rc<RefCell<Option<Rc<AgentToolsRuntime>>>> = Rc::default();
    let api = {
        let (open, close_on_read, closing) = (open.clone(), close_on_read.clone(), closing.clone());
        FakeDaemonApi::new().on_fn(DaemonMethod::Get, "/api/sessions/*", move |_| {
            if close_on_read.get() {
                open.set(false);
                closing.borrow_mut().take().unwrap().thread_closed("t1");
            }
            Ok(DaemonResponse { status: 200, body: json!({ "head": { "runtimeMode": "full-access" } }) })
        })
    };
    let opening = opened.clone();
    let runtime = create_agent_tools_runtime(AgentToolsRuntimeDeps {
        base_dir: dir.path().into(),
        publish: Rc::new(move |_, _, payload| {
            if let Some(id) = payload.pointer("/opened/approvalId").and_then(Value::as_str) {
                opening.push(id.to_owned());
            }
        }),
        on_approvals_changed: Rc::new(|_| {}),
        tab: Rc::new(move |id| (open.get() && id == "t1").then(|| AgentToolsTab { project_path: PROJECT.into(), ..Default::default() })),
        agent_of: Rc::new(|_| Some("claude".into())),
        api: Rc::new(move || Some(api.clone())),
        project_exists: None,
        logger: Some(console::silent()),
        timeout_ms: None,
    });
    runtime.load().await;
    closing.replace(Some(runtime.clone()));
    let port = runtime.port.clone();
    let waiting = rt::spawn(async move { port.request(card(), AbortSignal::never()).await });
    let id = opened.next().await;
    runtime.approvals.answer("t1", &id, &json!({ "decision": "approve", "grant": "chat" })).await.unwrap();
    let outcome = approved(waiting).await;
    close_on_read.set(true);
    assert_eq!(committed(&outcome).await, None);
    assert!(runtime.tools.settings_view().grants.is_empty());
    runtime.shutdown().await;
}
