//! Port of apps/daemon/src/session-tools/session-tools-refresh.test.ts: the chat transport's daemon half.
//! The socket-only manifest route (every chat tool for every chat, none always-Admin for a workflow-owned one), the daemon-pointing
//! reads behind its deny list (fail closed), and the pushes to the host (a refused launch's manifest once its denials are known; a refresh of every
//! open chat).
use super::*;
use fastify::Inject;
use orq_api_5::api_pkg::{SessionOwner, SessionSummary};
use orq_contracts_1::mcp::daemon_api_contract::DaemonResponse;
use orq_mcp_3::mcp::fixtures::chat_summary;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AdminFamily, ApprovalPreview, Audience, OrquesterTool, READ_ONLY, ScopeClaim, ScopeReads, Tier, ToolArgs, ToolSpec, ToolsetId, define_tool,
};
use rt::promise::{Deferred, after_microtasks};
use zod::z;

fn tool_of(name: &str, toolset: ToolsetId, tier: Tier) -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: name.into(),
        title: name.into(),
        description: name.into(),
        input: z::shape([("x", z::string().optional())]),
        audiences: vec![Audience::Chat],
        toolset,
        tier: tier.into(),
        annotations: READ_ONLY,
    };
    let tool = OrquesterTool::new(
        spec,
        |_: ToolArgs, _| async { Ok(ScopeClaim { reads: ScopeReads::None, ..ScopeClaim::default() }) },
        |_, _| async { Ok(ToolArgs::new()) },
    );
    if tier != Tier::Admin {
        return define_tool(tool);
    }
    let title = name.to_owned();
    define_tool(tool.with_admin_family(AdminFamily::Workflows).with_approval(move |_, _| {
        let title = title.clone();
        async move { Ok(ApprovalPreview { title: title.clone(), scope_label: title, ..Default::default() }) }
    }))
}

const ALL: [&str; 4] = ["list_sessions", "list_workflows", "update_todos", "create_workflow"];
/// What a workflow-owned chat is told of: no Admin tool.
const OWNED: [&str; 3] = ["list_sessions", "list_workflows", "update_todos"];

fn catalog(more: &[&str]) -> Rc<[AnyOrquesterTool]> {
    [
        tool_of(ALL[0], ToolsetId::Core, Tier::Read),
        tool_of(ALL[1], ToolsetId::Reads, Tier::Read),
        tool_of(ALL[2], ToolsetId::Notes, Tier::Read),
        tool_of(ALL[3], ToolsetId::WorkflowAuthoring, Tier::Admin),
    ]
    .into_iter()
    .chain(more.iter().map(|name| tool_of(name, ToolsetId::Knowledge, Tier::Read)))
    .collect()
}

#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl Logger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}
impl Warnings {
    fn len(&self) -> usize {
        self.0.borrow().len()
    }
    fn some(&self, text: &str) -> bool {
        self.0.borrow().iter().any(|line| line.contains(text))
    }
}

/// A rig: one chat per agent, the host recorded.
struct Rig {
    api: Rc<FakeDaemonApi>,
    pushed: Rc<RefCell<Vec<(String, SessionToolsManifest)>>>,
    warnings: Rc<Warnings>,
    refresher: Rc<SessionToolsRefresher>,
    host_answer: Rc<Cell<Option<SessionToolsRefreshApplied>>>,
}

fn thread(agent_id: AgentAdapterId) -> SessionToolsRefreshThread {
    SessionToolsRefreshThread::new(agent_id, "system", "/w/acme/api")
}

fn rig() -> Rig {
    rig_with(|_| {})
}

fn rig_with(over: impl FnOnce(&mut SessionToolsRefreshDeps)) -> Rig {
    let api = FakeDaemonApi::new();
    let pushed: Rc<RefCell<Vec<(String, SessionToolsManifest)>>> = Rc::default();
    let host_answer = Rc::new(Cell::new(Some(SessionToolsRefreshApplied::Live)));
    let warnings: Rc<Warnings> = Rc::default();
    let (serving, records, answers) = (api.clone(), pushed.clone(), host_answer.clone());
    let mut deps = SessionToolsRefreshDeps::new(
        |id| match id {
            "claude-1" => Some(thread(AgentAdapterId::Claude)),
            "codex-1" => Some(thread(AgentAdapterId::Codex)),
            _ => None,
        },
        || vec!["claude-1".into(), "codex-1".into()],
        || catalog(&[]),
        move || Some(serving.clone() as Rc<dyn DaemonApi>),
        Rc::new(move |thread_id, manifest| {
            records.borrow_mut().push((thread_id, manifest));
            let answer = answers.get().map(|applied| SessionToolsRefreshResponse { applied });
            Box::pin(async move { Ok(answer) })
        }),
    );
    deps.logger = Some(warnings.clone());
    over(&mut deps);
    let r = Rig { api, pushed, warnings, refresher: SessionToolsRefresher::new(deps), host_answer };
    r.sessions(&[tab("claude-1", "claude"), tab("codex-1", "codex")]);
    r.pointing(200, servers(&[]));
    r
}

fn tab(id: &str, ref_id: &str) -> SessionSummary {
    SessionSummary { id: id.into(), ref_id: ref_id.into(), ..chat_summary() }
}

fn owned(owner: Value) -> SessionSummary {
    let owner: SessionOwner = json::from_value(owner).unwrap();
    SessionSummary { owner: Some(owner), ..tab("claude-1", "claude") }
}

/// `{ servers: [{ agent, home: "system", scope: "user", name, reason }] }`.
fn servers(listed: &[(&str, &str, &str)]) -> Value {
    let listed: Vec<Value> = listed
        .iter()
        .map(|(agent, name, reason)| json!({ "agent": agent, "home": "system", "scope": "user", "name": name, "reason": reason }))
        .collect();
    json!({ "servers": listed })
}

impl Rig {
    fn sessions(&self, sessions: &[SessionSummary]) {
        self.api.on(DaemonMethod::Get, "/api/sessions", DaemonResponse { status: 200, body: json::to_value(&sessions) });
    }
    fn pointing(&self, status: i64, body: Value) {
        self.api.on(DaemonMethod::Get, AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE, DaemonResponse { status, body });
    }
    async fn daemon_pointing(&self) -> Option<Vec<String>> {
        Some(self.refresher.daemon_pointing().await?.iter().map(|server| server.name.clone()).collect())
    }
    async fn launch(&self, thread_id: &str) -> ThreadManifest {
        self.refresher.manifest(thread_id, SessionToolsManifestPurpose::Launch).await
    }
    /// The manifest of an open chat (not `NoThread`, not `Unavailable`).
    async fn manifest(&self, thread_id: &str) -> SessionToolsManifest {
        self.launch(thread_id).await.manifest().expect("a manifest")
    }
    async fn push(&self, thread_id: &str) -> RefreshAnswer {
        self.refresher.push(thread_id).await.unwrap()
    }
    /// Every daemon-pointing read waits for `gate`; how many began.
    fn gate_pointing(&self, gate: &Promise<()>) -> Rc<Cell<usize>> {
        let (api, gate, reads) = (Rc::downgrade(&self.api), gate.clone(), Rc::new(Cell::new(0)));
        let counted = reads.clone();
        self.api.overrides.borrow_mut().request = Some(Rc::new(move |method, path, opts| {
            let (api, gate, counted) = (api.upgrade().unwrap(), gate.clone(), counted.clone());
            Box::pin(async move {
                if path == AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE {
                    counted.set(counted.get() + 1);
                    gate.await;
                }
                api.default_request(method, &path, opts).await
            })
        }));
        reads
    }
}

fn route_app(refresher: &Rc<SessionToolsRefresher>, authorize_host: impl Fn(Option<&str>) -> bool + 'static) -> Fastify {
    let app = Fastify::new(Default::default());
    register_session_tools_manifest_route(
        &app,
        SessionToolsManifestRouteDeps { authorize_host: Rc::new(authorize_host), refresher: refresher.clone() },
    );
    app
}

/// the manifest: every chat tool, for any agent with nothing configured; its block and denials; no Admin tool for a workflow-owned chat
#[rt::test]
async fn the_manifest() {
    let r = rig();
    r.pointing(200, servers(&[("claude", "orquester_remote", "bearer"), ("codex", "codex_remote", "url")]));
    for thread_id in ["claude-1", "codex-1"] {
        assert_eq!(r.manifest(thread_id).await.tools, ALL, "{thread_id}");
    }
    let manifest = r.manifest("claude-1").await;
    assert_eq!(manifest.deny, ["orquester_remote"]);
    assert!(manifest.instructions.starts_with("## Orquester"));
    assert!(!manifest.instructions.contains("request_toolset") && !manifest.instructions.contains("Off at chat start"));
    assert_eq!(r.launch("nobody").await, ThreadManifest::NoThread);
    // Owned by a workflow run: no always-Admin tool advertised.
    r.sessions(&[owned(json!({ "kind": "workflow", "workflowId": "wf", "runId": "r" }))]);
    assert_eq!(r.manifest("claude-1").await.tools, OWNED);
    // Unreadable: fail closed (treated as owned).
    r.api.on(DaemonMethod::Get, "/api/sessions", DaemonResponse { status: 503, body: json!({ "code": "UNAVAILABLE" }) });
    assert_eq!(r.manifest("claude-1").await.tools, OWNED);
}

/// the daemon-pointing read: reused while fresh, read again once invalidated
#[rt::test]
async fn the_daemon_pointing_read() {
    let now = Rc::new(Cell::new(0));
    let clock = now.clone();
    let r = rig_with(|deps| deps.now = Some(Rc::new(move || clock.get())));
    assert_eq!(r.daemon_pointing().await, Some(vec![]), "none configured");
    r.pointing(200, servers(&[("claude", "a", "url")]));
    assert_eq!(r.daemon_pointing().await, Some(vec![]), "cached for 30 s");
    r.refresher.invalidate_daemon_pointing();
    assert_eq!(r.daemon_pointing().await.unwrap().len(), 1);
    r.pointing(500, json!({}));
    now.set(60_000);
    assert_eq!(r.daemon_pointing().await.unwrap().len(), 1, "a failed read keeps the last good list");
    assert_eq!(r.warnings.len(), 1, "and says so");
}

/// fail closed after an invalidation too: a failed re-read answers the last GOOD list, never []
#[rt::test]
async fn a_failed_re_read_answers_the_last_good_list() {
    let r = rig();
    r.pointing(200, servers(&[("claude", "orquester_remote", "bearer")]));
    assert_eq!(r.daemon_pointing().await.unwrap().len(), 1);
    r.refresher.invalidate_daemon_pointing();
    r.pointing(500, json!({}));
    assert_eq!(r.daemon_pointing().await.unwrap(), ["orquester_remote"]);
    assert_eq!(r.manifest("claude-1").await.deny, ["orquester_remote"], "the denial stays");
    assert!(r.warnings.len() >= 1);
}

/// the route's own refusals (its {error: {code}} envelope: a 404, a 400 for a projectPath
/// outside the workspaces root) are failed reads: the last good list, else unavailable (503)
#[rt::test]
async fn the_detections_own_refusals_are_failed_reads() {
    let outside = json!({ "error": { "code": "INVALID_REQUEST", "message": "projectPath is not a project under the workspaces root." } });
    for (status, body) in [(404, json!({ "error": { "code": "AGENT_NOT_FOUND", "message": "x" } })), (400, outside)] {
        let never = rig();
        never.pointing(status, body.clone());
        assert_eq!(never.daemon_pointing().await, None, "{status}: never read → unavailable");
        assert_eq!(never.launch("claude-1").await, ThreadManifest::Unavailable, "the manifest route answers 503; the host uses its keyed fallback");
        let good = rig();
        good.pointing(200, servers(&[("claude", "orquester_remote", "bearer")]));
        assert_eq!(good.daemon_pointing().await.unwrap().len(), 1);
        good.refresher.invalidate_daemon_pointing();
        good.pointing(status, body);
        assert_eq!(good.manifest("claude-1").await.deny, ["orquester_remote"], "{status}: the last good list stays");
    }
}

/// fail closed: with no good read ever, a failed read makes the manifest unavailable (503), every failure warned
#[rt::test]
async fn no_good_read_ever_makes_the_manifest_unavailable() {
    let r = rig();
    r.pointing(500, json!({}));
    assert_eq!(r.daemon_pointing().await, None);
    assert_eq!(r.launch("claude-1").await, ThreadManifest::Unavailable);
    assert_eq!(r.warnings.len(), 2);
    let app = route_app(&r.refresher, |_| true);
    let res = app.inject(Inject::post(daemon_routes_for_host::SESSION_TOOLS_MANIFEST).json(&json!({ "threadId": "claude-1" }))).await.unwrap();
    assert_eq!(res.status_code, 503, "the host falls back to what it knows for that launch");
    // Nothing can be pushed then either.
    assert_eq!(r.push("claude-1").await, RefreshAnswer::NoHost);
    assert!(r.pushed.borrow().is_empty());
    // Once a read succeeds the manifest is back.
    r.pointing(200, json!({ "servers": [] }));
    assert_eq!(r.manifest("claude-1").await.deny, Vec::<String>::new());
    app.close().await.unwrap();
}

/// the manifest route: socket-only bearer, 404 for no chat, every chat tool for a launch or a look
#[rt::test]
async fn the_manifest_route() {
    let r = rig();
    let app = route_app(&r.refresher, |authorization| authorization == Some("Bearer host"));
    let post = |body: Value, authorization: &str| {
        app.inject(Inject::post(daemon_routes_for_host::SESSION_TOOLS_MANIFEST).header("authorization", authorization).json(&body))
    };
    assert_eq!(post(json!({ "threadId": "claude-1" }), "Bearer nope").await.unwrap().status_code, 401);
    assert_eq!(post(json!({}), "Bearer host").await.unwrap().status_code, 400);
    let missing = post(json!({ "threadId": "ghost" }), "Bearer host").await.unwrap();
    assert_eq!(missing.status_code, 404);
    assert_eq!(missing.json().unwrap()["code"], "THREAD_NOT_FOUND");
    let check = post(json!({ "threadId": "claude-1", "purpose": "check" }), "Bearer host").await.unwrap();
    assert_eq!(check.status_code, 200);
    assert_eq!(check.json().unwrap()["tools"], json!(ALL));
    let launch = post(json!({ "threadId": "claude-1" }), "Bearer host").await.unwrap().json().unwrap();
    assert_eq!(launch["tools"], json!(ALL));
    assert_eq!(launch.get("toolsets"), None, "the legacy toolsets field is no longer sent");
    app.close().await.unwrap();
}

/// a push hands the host the chat's manifest and answers what the host did with it
#[rt::test]
async fn a_push_answers_what_the_host_did() {
    let r = rig();
    assert_eq!(r.push("claude-1").await, RefreshAnswer::Live);
    {
        let pushed = r.pushed.borrow();
        assert_eq!(pushed.len(), 1);
        assert_eq!(pushed[0].0, "claude-1");
        assert_eq!(pushed[0].1.tools, ALL);
    }
    r.host_answer.set(Some(SessionToolsRefreshApplied::NextIdle));
    assert_eq!(r.push("codex-1").await, RefreshAnswer::NextIdle);
    r.host_answer.set(Some(SessionToolsRefreshApplied::Unchanged));
    assert_eq!(r.push("codex-1").await, RefreshAnswer::Unchanged);
    r.host_answer.set(None);
    assert_eq!(r.push("codex-1").await, RefreshAnswer::NoHost);
    assert_eq!(r.push("nobody").await, RefreshAnswer::NoHost);
    let seqs: Vec<i64> = r.pushed.borrow().iter().map(|(_, manifest)| manifest.seq.unwrap()).collect();
    assert_eq!(seqs.len(), 4, "no push for a chat that is not open");
    // Pushes are sequenced within this daemon process.
    assert!(seqs.is_sorted(), "{seqs:?}");
}

/// a refresh of every open chat pushes each chat exactly once and reports each answer
#[rt::test]
async fn a_refresh_pushes_every_open_chat_once() {
    let ids: Vec<String> = (0..10).map(|i| format!("codex-{i}")).collect();
    let pushed: Rc<RefCell<Vec<String>>> = Rc::default();
    let (open, listed, records) = (ids.clone(), ids.clone(), pushed.clone());
    let r = rig_with(|deps| {
        deps.thread = Rc::new(move |id| open.iter().any(|open| open == id).then(|| thread(AgentAdapterId::Codex)));
        deps.open_threads = Rc::new(move || listed.clone());
        deps.push_to_host = Rc::new(move |id, _| {
            records.borrow_mut().push(id);
            Box::pin(async { Ok(Some(SessionToolsRefreshResponse { applied: SessionToolsRefreshApplied::NextIdle })) })
        });
    });
    let answers = r.refresher.refresh().await;
    let mut pushed = pushed.take();
    pushed.sort();
    assert_eq!(pushed, ids);
    let mut answers: Vec<(String, RefreshAnswer)> = answers.into_iter().collect();
    answers.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(answers, ids.into_iter().map(|id| (id, RefreshAnswer::NextIdle)).collect::<Vec<_>>());
}

/// manifests carry this daemon's epoch beside the sequence
#[rt::test]
async fn manifests_carry_the_epoch() {
    let r = rig();
    let a = r.manifest("codex-1").await;
    let b = r.manifest("codex-1").await;
    assert!(a.epoch.is_some());
    assert_eq!(a.epoch, b.epoch);
    assert!(b.seq.unwrap() > a.seq.unwrap());
    assert_ne!(a.epoch, rig().manifest("codex-1").await.epoch, "another daemon process, another epoch");
}

/// the daemon-pointing read is bounded: no answer in time, nothing ever read → unavailable
#[rt::test(paused)]
async fn the_daemon_pointing_read_is_bounded() {
    let r = rig_with(|deps| deps.pointing_read_timeout_ms = Some(20));
    // The daemon-pointing read never answers: bounded at 20 ms, then the build goes on (no read ever → unavailable).
    let slow = Deferred::<()>::new();
    r.gate_pointing(&slow.promise());
    assert_eq!(r.daemon_pointing().await, None, "timed out, nothing ever read: unavailable");
    slow.resolve(());
    // The read that outlived the bound still lands: the next caller gets its list.
    assert_eq!(r.daemon_pointing().await, Some(vec![]));
}

/// concurrent manifests share ONE daemon-pointing read
#[rt::test]
async fn concurrent_manifests_share_one_read() {
    let r = Rc::new(rig());
    let gate = Deferred::<()>::new();
    let reads = r.gate_pointing(&gate.promise());
    let (one, two, three) = (r.clone(), r.clone(), r.clone());
    let claude = rt::spawn(async move { one.launch("claude-1").await });
    let codex = rt::spawn(async move { two.launch("codex-1").await });
    let pointing = rt::spawn(async move { three.daemon_pointing().await });
    gate.resolve(());
    let (claude, codex, servers) = (claude.await, codex.await, pointing.await);
    assert_eq!(reads.get(), 1, "one read in flight, shared");
    assert_ne!(claude, ThreadManifest::Unavailable);
    assert_ne!(codex, ThreadManifest::Unavailable);
    assert_eq!(servers, Some(vec![]));
}

/// the session list read inside a manifest is bounded: no answer in time counts as workflow-owned
#[rt::test(paused)]
async fn the_session_list_read_is_bounded() {
    let r = rig_with(|deps| deps.sessions_read_timeout_ms = Some(20));
    let api = Rc::downgrade(&r.api);
    r.api.overrides.borrow_mut().request = Some(Rc::new(move |method, path, opts| {
        let api = api.upgrade().unwrap();
        Box::pin(async move {
            if path == "/api/sessions" {
                std::future::pending::<()>().await;
            }
            api.default_request(method, &path, opts).await
        })
    }));
    assert_eq!(r.manifest("claude-1").await.tools, OWNED, "no Admin tool (fail closed)");
    assert!(r.warnings.some("session list did not answer"));
}

/// a chat refused for unknown denials gets its manifest pushed once the daemon-pointing read lands
#[rt::test(paused)]
async fn a_refused_chat_gets_its_manifest_once_the_read_lands() {
    let pushed_to = Deferred::<(String, Vec<String>)>::new();
    let pushed_once = pushed_to.promise();
    let r = rig_with(|deps| {
        deps.pointing_read_timeout_ms = Some(20);
        deps.push_to_host = Rc::new(move |thread_id, manifest| {
            pushed_to.resolve((thread_id, manifest.deny));
            Box::pin(async { Ok(Some(SessionToolsRefreshResponse { applied: SessionToolsRefreshApplied::Unchanged })) })
        });
    });
    r.pointing(200, servers(&[("codex", "codex_remote", "url")]));
    let gate = Deferred::<()>::new();
    r.gate_pointing(&gate.promise());
    // The read outlasts the launch's bound: the manifest route answers 503…
    assert_eq!(r.launch("codex-1").await, ThreadManifest::Unavailable);
    // …and when the read lands, the host (whose launch waits for its denials) is handed the manifest.
    gate.resolve(());
    assert_eq!(pushed_once.await, ("codex-1".to_owned(), vec!["codex_remote".to_owned()]));
}

/// a chat started in a directory inside its project is denied the servers configured on the way down to it
#[rt::test]
async fn a_chat_in_a_directory_is_denied_the_servers_on_the_way() {
    let r = rig_with(|deps| {
        deps.thread = Rc::new(|id| {
            (id == "codex-1").then(|| SessionToolsRefreshThread { cwd: Some("/w/acme/api/packages/app".into()), ..thread(AgentAdapterId::Codex) })
        });
    });
    let queries: Rc<RefCell<Vec<Value>>> = Rc::default();
    let asked = queries.clone();
    let project = |path: &str, name: &str| json!({ "agent": "codex", "home": "system", "scope": "project", "projectPath": path, "name": name, "reason": "url" });
    r.api.on_fn(DaemonMethod::Get, AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE, move |call| {
        asked.borrow_mut().push(json::to_value(&call.query));
        let servers = if call.query.as_ref().is_some_and(|query| query.contains_key("cwd")) {
            vec![
                project("/w/acme/api", "root_remote"),
                project("/w/acme/api/packages", "sub_remote"),
                project("/w/acme/api/packages/app", "cwd_remote"),
                project("/w/acme/api/docs", "sibling_remote"),
            ]
        } else {
            vec![project("/w/acme/api", "from_the_root_read")]
        };
        Ok(DaemonResponse { status: 200, body: json!({ "servers": servers }) })
    });
    let deny = r.manifest("codex-1").await.deny;
    assert_eq!(deny, ["cwd_remote", "root_remote", "sub_remote"], "never a sibling directory's (Codex refuses a name its config lacks)");
    // Only its own read: what loads at ITS cwd (Codex's trust and layers are decided for it).
    assert_eq!(*queries.borrow(), [json!({ "projectPath": "/w/acme/api", "cwd": "/w/acme/api/packages/app" })]);
}

/// a refused chat stays remembered until a push actually reached the host
#[rt::test]
async fn a_refused_chat_stays_remembered_until_a_push_landed() {
    let delivered = Rc::new(Cell::new(false));
    let pushes: Rc<RefCell<Vec<String>>> = Rc::default();
    let pushed: Rc<RefCell<Deferred<()>>> = Rc::new(RefCell::new(Deferred::new()));
    let (delivers, records, tells) = (delivered.clone(), pushes.clone(), pushed.clone());
    let r = rig_with(|deps| {
        deps.push_to_host = Rc::new(move |thread_id, _| {
            records.borrow_mut().push(thread_id);
            tells.borrow().resolve(());
            let answer = delivers.get().then_some(SessionToolsRefreshResponse { applied: SessionToolsRefreshApplied::Unchanged });
            Box::pin(async move { Ok(answer) })
        });
    });
    // The next push to reach `push_to_host`, its answer taken in.
    let next_push = || {
        let (pushed, next) = (pushed.clone(), pushed.borrow().promise());
        async move {
            next.await;
            pushed.replace(Deferred::new());
            after_microtasks(20).await;
        }
    };
    r.pointing(500, json!({}));
    assert_eq!(r.launch("codex-1").await, ThreadManifest::Unavailable);
    // A read lands, but the push reaches no host (it timed out, or restarts): still remembered.
    r.pointing(200, json!({ "servers": [] }));
    assert_eq!(r.daemon_pointing().await, Some(vec![]));
    next_push().await;
    assert_eq!(*pushes.borrow(), ["codex-1"]);
    // The chat's own later launch manifest (one the host may have given up on) pushes again; this one lands.
    delivered.set(true);
    assert_ne!(r.launch("codex-1").await, ThreadManifest::Unavailable);
    next_push().await;
    assert_eq!(*pushes.borrow(), ["codex-1", "codex-1"]);
    // Delivered: nothing more is owed to it.
    assert_ne!(r.launch("codex-1").await, ThreadManifest::Unavailable);
    after_microtasks(20).await;
    assert_eq!(*pushes.borrow(), ["codex-1", "codex-1"], "a delivered manifest is not pushed again");
}

/// a chat refused a second time is pushed its manifest within the window of its newest launch
#[rt::test]
async fn a_chat_refused_again_is_pushed_within_its_newest_window() {
    let now = Rc::new(Cell::new(4_000));
    let clock = now.clone();
    let r = rig_with(|deps| deps.now = Some(Rc::new(move || clock.get())));
    r.pointing(500, json!({}));
    assert_eq!(r.launch("codex-1").await, ThreadManifest::Unavailable);
    now.set(20_000);
    assert_eq!(r.launch("codex-1").await, ThreadManifest::Unavailable);
    r.pointing(200, servers(&[]));
    now.set(28_000);
    r.daemon_pointing().await;
    after_microtasks(20).await;
    assert_eq!(r.pushed.borrow().iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["codex-1"]);
}

/// a daemon-pointing read that an invalidation overtook is made again, never served as fresh
#[rt::test]
async fn a_read_an_invalidation_overtook_is_made_again() {
    let r = Rc::new(rig());
    let gate = Deferred::<()>::new();
    let (api, held, reads) = (Rc::downgrade(&r.api), gate.promise(), Rc::new(Cell::new(0)));
    let counted = reads.clone();
    r.api.overrides.borrow_mut().request = Some(Rc::new(move |method, path, opts| {
        let (api, held, counted) = (api.upgrade().unwrap(), held.clone(), counted.clone());
        Box::pin(async move {
            let answer = api.default_request(method, &path, opts).await;
            if path == AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE && counted.replace(counted.get() + 1) == 0 {
                held.await;
            }
            answer
        })
    }));
    let (one, two) = (r.clone(), r.clone());
    let before = rt::spawn(async move { one.daemon_pointing().await });
    after_microtasks(20).await;
    assert_eq!(reads.get(), 1, "the first read has its (old) list and is still in flight");
    r.pointing(200, servers(&[("claude", "added", "url")]));
    r.refresher.invalidate_daemon_pointing();
    let during = rt::spawn(async move { two.manifest("claude-1").await.deny });
    gate.resolve(());
    assert_eq!(before.await.unwrap(), ["added"]);
    assert_eq!(during.await, ["added"]);
    assert_eq!(r.manifest("claude-1").await.deny, ["added"]);
    assert_eq!(reads.get(), 2, "the second read is cached");
}

/// the first list ever read, overtaken by an invalidation, still serves when the read made again fails
#[rt::test]
async fn an_overtaken_first_list_serves_when_the_next_read_fails() {
    let r = Rc::new(rig());
    r.pointing(500, json!({}));
    assert_eq!(r.launch("claude-1").await, ThreadManifest::Unavailable);
    let (weak, reads) = (Rc::downgrade(&r), Cell::new(0));
    r.api.on_fn(DaemonMethod::Get, AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE, move |_| {
        if reads.replace(reads.get() + 1) > 0 {
            return Ok(DaemonResponse { status: 500, body: json!({}) });
        }
        weak.upgrade().unwrap().refresher.invalidate_daemon_pointing();
        Ok(DaemonResponse { status: 200, body: servers(&[("claude", "first", "url")]) })
    });
    assert_eq!(r.daemon_pointing().await.unwrap(), ["first"]);
    after_microtasks(20).await;
    let pushed: Vec<_> = r.pushed.borrow().iter().map(|(id, manifest)| (id.clone(), manifest.deny.clone())).collect();
    assert_eq!(pushed, [("claude-1".to_owned(), vec!["first".to_owned()])], "the refused chat gets it too");
}

/// What the chat's knowledge read does.
#[derive(Clone)]
enum View {
    Is(ManifestKnowledge),
    Fails,
    Hangs,
}

/// The read [`SessionToolsRefreshDeps::knowledge_for_session`] makes, as `view` says, and the chats asked for.
fn knowledge(view: &Rc<RefCell<View>>) -> (KnowledgeForSession, Rc<RefCell<Vec<String>>>) {
    let (view, reads) = (view.clone(), Rc::new(RefCell::new(vec![])));
    let asked: Rc<RefCell<Vec<String>>> = reads.clone();
    let read: KnowledgeForSession = Rc::new(move |thread_id| {
        asked.borrow_mut().push(thread_id.to_owned());
        let view = view.borrow().clone();
        Box::pin(async move {
            match view {
                View::Is(knowledge) => Ok(knowledge),
                View::Fails => Err(rt::Error::new("store down")),
                View::Hangs => std::future::pending().await,
            }
        })
    });
    (read, reads)
}

/// Every tool of the catalog, and `more`.
fn all_and<'a>(more: &[&'a str]) -> Vec<&'a str> {
    [&ALL[..], more].concat()
}

/// Knowledge Graph: the chat's knowledge view is read fresh for every manifest; failing or unanswered it counts as off
#[rt::test(paused)]
async fn the_knowledge_view_is_read_fresh() {
    const KNOWLEDGE: [&str; 3] = ["knowledge_search", "knowledge_save", "knowledge_worker_next_task"];
    let seo = ManifestKnowledge { enabled: true, searchable: true, visible_collection_names: vec!["SEO".into()], ..Default::default() };
    let view = Rc::new(RefCell::new(View::Is(seo)));
    let (read, reads) = knowledge(&view);
    let r = rig_with(|deps| {
        deps.catalog = Rc::new(|| catalog(&KNOWLEDGE));
        deps.knowledge_info_timeout_ms = Some(20);
        deps.knowledge_for_session = Some(read);
    });
    let on = r.manifest("claude-1").await;
    assert_eq!(on.tools, all_and(&["knowledge_search", "knowledge_save"]));
    assert!(on.instructions.contains("\nKnowledge: SEO. Search it (knowledge_search)"), "{}", on.instructions);
    // A profile edit is seen by the next manifest (and so by the next push): nothing is cached.
    view.replace(View::Is(ManifestKnowledge { enabled: true, ..Default::default() }));
    let blind = r.manifest("claude-1").await;
    assert_eq!(blind.tools, all_and(&["knowledge_save"]));
    assert!(!blind.instructions.contains("Knowledge:"));
    view.replace(View::Is(ManifestKnowledge { enabled: true, worker: true, ..Default::default() }));
    assert_eq!(r.manifest("claude-1").await.tools, ["knowledge_worker_next_task"]);
    assert_eq!(*reads.borrow(), ["claude-1", "claude-1", "claude-1"]);
    for failing in [View::Fails, View::Hangs] {
        view.replace(failing);
        let off = r.manifest("claude-1").await;
        assert_eq!(off.tools, ALL, "the plugin counts as off");
        assert!(!off.instructions.contains("Knowledge:"));
    }
    assert!(r.warnings.some("knowledge read failed"));
    assert!(r.warnings.some("knowledge read did not answer in time"));
    // Unwired (the integration not there yet): off.
    assert_eq!(rig_with(|deps| deps.catalog = Rc::new(|| catalog(&KNOWLEDGE))).manifest("claude-1").await.tools, ALL);
}

/// Knowledge Graph: a worker session (its owner in the session list) gets ONLY the worker tools even when the knowledge read fails, hangs or is
/// unwired
#[rt::test(paused)]
async fn a_worker_session_gets_only_the_worker_tools() {
    const KNOWLEDGE: [&str; 4] = ["knowledge_search", "knowledge_save", "knowledge_worker_next_task", "knowledge_worker_submit"];
    const WORKER: [&str; 2] = ["knowledge_worker_next_task", "knowledge_worker_submit"];
    let worker = [owned(json!({ "kind": "knowledge-indexer", "runId": "r1" }))];
    let view = Rc::new(RefCell::new(View::Fails));
    let (read, _) = knowledge(&view);
    let r = rig_with(|deps| {
        deps.catalog = Rc::new(|| catalog(&KNOWLEDGE));
        deps.knowledge_info_timeout_ms = Some(20);
        deps.knowledge_for_session = Some(read);
    });
    r.sessions(&worker);
    for (named, failing) in [("fails", View::Fails), ("hangs", View::Hangs)] {
        view.replace(failing);
        let manifest = r.manifest("claude-1").await;
        assert_eq!(manifest.tools, WORKER, "{named}");
        assert!(!manifest.instructions.contains("list_sessions") && !manifest.instructions.contains("update_todos"));
    }
    let unwired = || rig_with(|deps| deps.catalog = Rc::new(|| catalog(&KNOWLEDGE)));
    let owned = unwired();
    owned.sessions(&worker);
    assert_eq!(owned.manifest("claude-1").await.tools, WORKER);
    // A chat that is no worker is untouched by the owner check.
    assert_eq!(unwired().manifest("claude-1").await.tools, ALL);
}
