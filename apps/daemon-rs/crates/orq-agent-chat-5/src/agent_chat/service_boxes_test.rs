//! Port of apps/daemon/src/agent-chat/service-boxes.test.ts
//!
//! Agent chats of box projects on the daemon side: the create sends the host the box launch field (relay socket, the
//! box's facts, its tooling); the System account, a host without box support, a box that never connected and a destroyed box are refused before
//! anything is created; a host project's chat is unchanged. Also the socket-only sync route the agent host calls around a box CLI's life.
//!
//! The fake host and the service options are shared with `service_profiles_test.rs`.
use super::*;
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use orq_agent_chat_2::agent_chat::activity_ladder::ChatPushType;
use orq_agent_chat_2::agent_chat::box_host_routes::{BoxHostRoutesDeps, register_box_host_routes};
use orq_agent_chat_2::agent_chat::supervisor::NewServiceSessionOptions;
use orq_agent_chat_3::agent_chat::proxy_routes::register_agent_chat_routes;
use orq_agent_host_support_1::agent_host::host_protocol::daemon_routes_for_host;
use orq_api_5::api_pkg::{BoxOs, box_path_map_for};
use orq_api_agent_chat_13::api_pkg::agent_chat::agent_chat_routes;
use orq_boxes_1::boxes::contracts::{BoxConfigSync, BoxConnection, BoxEnsureSyncedOptions, BoxSyncScope, BoxTranscriptRequest, BoxTranscriptSync};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnectionOptions, local_box_connection};
use orq_config_3::config_pkg::{StoredBox, box_socket_path};
use rt::Deferred;
use rt::abort::AbortSignal;
use rt::events::Emitter;
use rt::fs::MkdirOptions;
use rt::http::{Server, create_server};
use rt::json::{self, from_value, stringify};
use rt::testing::{TempDir, temp_dir};
use rt::{Error, fs};
use serde_json::json;

/// What the fake host does with a request.
pub(super) enum Answer {
    Json(i64, Value),
    /// Drops the connection (a lost answer).
    Destroy,
}

/// An agent host on the appdir's own socket, with its token file.
pub(super) struct FakeHost {
    pub dir: TempDir,
    server: Server,
}
impl FakeHost {
    /// `answer`: `(method, url, body)`.
    pub async fn start(prefix: &str, answer: impl Fn(&str, &str, &str) -> Answer + 'static) -> Self {
        let dir = temp_dir(prefix);
        let token_path = agent_host_token_path(dir.path(), 0);
        fs::mkdir(&dir.join("daemon"), MkdirOptions::RECURSIVE).await.unwrap();
        fs::write_file(&token_path, "test-token\n").await.unwrap();
        fs::chmod(&token_path, 0o600).await.unwrap();
        let answer = Rc::new(answer);
        let server = create_server(move |req, res| {
            let (answer, req, res) = (answer.clone(), req.clone(), res.clone());
            rt::spawn(async move {
                let body = req.collect_text().await.unwrap();
                match answer(&req.method(), &req.url(), &body) {
                    Answer::Json(status, body) => {
                        res.write_head(status, [("content-type", "application/json")]).unwrap().end_with(stringify(&body));
                    }
                    Answer::Destroy => req.socket().unwrap().destroy(),
                }
            })
            .detach();
        });
        server.listen(agent_host_socket_path(dir.path(), "linux", 0).as_str()).await.unwrap();
        Self { dir, server }
    }
    pub async fn close(self) {
        self.server.close_all_connections();
        self.server.close().await.unwrap();
    }
}

/// The fake host's `/health`.
pub(super) fn health(host_instance_id: &str, capabilities: Option<Value>) -> Value {
    let mut health = json!({
        "ok": true,
        "protocolVersion": 1,
        "hostInstanceId": host_instance_id,
        "liveThreadIds": [],
        "activeTurnThreadIds": [],
        "pid": 111,
        "startedAt": "2026-10-20T00:00:00.000Z"
    });
    if let Some(capabilities) = capabilities {
        health["capabilities"] = capabilities;
    }
    health
}

/// No host is ever killed or spawned.
struct AdoptOnlyTmux;
#[async_trait(?Send)]
impl SupervisorTmux for AdoptOnlyTmux {
    async fn has_service_session(&self, _name: &str) -> Result<bool> {
        Ok(false)
    }
    async fn list_service_sessions(&self, _prefix: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn kill_service_session(&self, _name: &str) -> Result<()> {
        Err(Error::new("the fixture must never kill a host"))
    }
    async fn new_service_session(&self, _opts: NewServiceSessionOptions) -> Result<()> {
        Err(Error::new("the fixture must adopt the fake host"))
    }
}

struct Silent;
impl SummaryBroadcaster for Silent {
    fn publish(&self, _channel: &str, _type: &str, _payload: Value) {}
}
#[async_trait(?Send)]
impl SummaryPush for Silent {
    async fn notify_structural(&self, _session: &SessionSummary, _type: ChatPushType) {}
}

/// A service over `appdir` that knows one registry entry.
pub(super) fn options(appdir: &str, entry: Value, launch_env: impl Fn(&str) -> ChatLaunchEnv + 'static) -> AgentChatServiceOptions {
    let entry: RegistryEntry = from_value(entry).unwrap();
    let config_file = rt::path::join(&[appdir, ".claude.json"]);
    AgentChatServiceOptions {
        base_dir: appdir.into(),
        now: None,
        daemon_socket_path: None,
        platform: "linux".into(),
        cwd: appdir.into(),
        session_path: "/usr/bin".into(),
        env: Env::default(),
        tmux: Some(Rc::new(AdoptOnlyTmux)),
        broadcaster: Rc::new(Silent),
        push: Rc::new(Silent),
        registry_entry: Rc::new(move |ref_id| (ref_id == entry.id).then(|| entry.clone())),
        resolve_launch_env: Rc::new(move |_, ctx| {
            let account_id = Some(ctx.account_id.unwrap_or_else(|| "acc-1".into())).filter(|id| id != "system");
            let launch = account_id.map_or_else(ChatLaunchEnv::default, |id| ChatLaunchEnv { account_id: Some(id.clone()), ..launch_env(&id) });
            Box::pin(async move { Ok(Some(launch)) })
        }),
        system_claude_config_file: Rc::new(move || config_file.clone()),
        resolve_trusted_project_dir: Rc::new(|_| Box::pin(async { Ok(None) })),
        local_images: None,
        send_attachment: Rc::new(|_, _| Box::pin(async { Err(Error::new("no attachment is sent here")) })),
        html_preview: None,
        list_managed_accounts: None,
        session_profiles: None,
        git_status_short: None,
        logger: None,
    }
}

/// The refusal is a [`ChatSessionError`] with this code.
#[track_caller]
pub(super) fn assert_refused<T>(outcome: Result<T>, code: &str) -> Error {
    let error = outcome.err().expect("refused");
    assert!(error.is::<ChatSessionError>(), "{error:?}");
    assert_eq!(error.code(), Some(code), "{error:?}");
    error
}

fn claude() -> Value {
    json!({
        "id": "claude",
        "name": "Claude Code",
        "kind": "agent",
        "bin": ["claude"],
        "resolvedBin": "/usr/bin/claude",
        "enabled": true,
        "installState": "idle",
        "env": {},
        "chat": { "adapter": "claude" }
    })
}

type Locate = Rc<dyn Fn(&str) -> ProjectLocation>;

struct Fixture {
    host: FakeHost,
    service: Rc<AgentChatService>,
    /// The `POST /threads` bodies.
    created: Rc<RefCell<Vec<Value>>>,
    /// The status `DELETE /threads/:id` is answered with, how many came, and who waits for the next.
    delete_status: Rc<Cell<i64>>,
    deletes: Rc<Cell<usize>>,
    next_delete: Rc<RefCell<Deferred<()>>>,
    /// The boxes' connection changes.
    links: Emitter<(String, bool)>,
}
impl Fixture {
    async fn new(locate: Locate) -> Self {
        Self::with(locate, true).await
    }
    async fn with(locate: Locate, boxes_capability: bool) -> Self {
        let created: Rc<RefCell<Vec<Value>>> = Rc::default();
        let creates = created.clone();
        let (delete_status, deletes, next_delete) = (Rc::new(Cell::new(200)), Rc::new(Cell::new(0)), Rc::new(RefCell::new(Deferred::new())));
        let (status, count, waiting) = (delete_status.clone(), deletes.clone(), next_delete.clone());
        let host = FakeHost::start("orq-chat-boxes-", move |method, url, body| match (method, url) {
            (_, "/health") => {
                let capabilities = if boxes_capability { json!({ "sessionProfiles": 1, "boxes": 1 }) } else { json!({ "sessionProfiles": 1 }) };
                Answer::Json(200, health("host-1", Some(capabilities)))
            }
            ("POST", "/threads") => {
                creates.borrow_mut().push(json::parse(body).unwrap());
                Answer::Json(200, json!({}))
            }
            ("DELETE", _) => {
                count.set(count.get() + 1);
                waiting.borrow().resolve(());
                Answer::Json(status.get(), json!({}))
            }
            _ => Answer::Json(200, json!({})),
        })
        .await;
        let service = AgentChatService::new(options(host.dir.path(), claude(), |account| ChatLaunchEnv {
            env: Env::from([("CLAUDE_CONFIG_DIR".to_owned(), format!("/accounts/{account}"))]),
            ..Default::default()
        }));
        let links: Emitter<(String, bool)> = Emitter::new();
        let connections = links.clone();
        service.set_boxes(ChatBoxes {
            locate,
            on_connection_change: Rc::new(move |listener| connections.on(move |(box_id, connected)| listener(box_id, *connected))),
            tooling: Some(Rc::new(|_| SessionToolingContribution {
                path_prepend: vec!["/var/lib/orq-agent/tools/bin".into()],
                ..Default::default()
            })),
        });
        service.init().await.unwrap();
        Self { host, service, created, delete_status, deletes, next_delete, links }
    }
    async fn create(&self, extra: Value) -> Result<SessionSummary> {
        let mut body = json!({ "kind": "agent-chat", "refId": "claude", "projectPath": "/w/boxed", "cwd": "/w/boxed", "accountId": "acc-1" });
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.service.create_session(CreateAgentChatRequest::from_body(&body), 0).await
    }
    async fn cleanup(self) {
        self.service.stop().await;
        self.host.close().await;
    }
}

fn connection() -> Rc<dyn BoxConnection> {
    local_box_connection(LocalBoxConnectionOptions {
        box_id: Some("box-1".into()),
        sys: BoxSysInfoOverrides {
            os: Some(BoxOs::Linux),
            home: Some("/root".into()),
            agent_path: Some("/usr/local/bin/orq-agent".into()),
            ..Default::default()
        },
        ..Default::default()
    })
}

fn located(record: StoredBox, connection: Option<Rc<dyn BoxConnection>>) -> ProjectLocation {
    ProjectLocation::Box { box_id: "box-1".into(), record: Rc::new(StoredBox { id: "box-1".into(), ..record }), connection }
}

/// `/w/boxed` lives in a box with this record state; everything else is the host's.
fn in_box_with(state: &str, connected: bool, provider: &str) -> Locate {
    let record = StoredBox { state: state.into(), provider: provider.into(), ..Default::default() };
    let connection = connected.then(connection);
    Rc::new(move |path| if path.starts_with("/w/boxed") { located(record.clone(), connection.clone()) } else { ProjectLocation::Host })
}
fn in_box(state: &str) -> Locate {
    in_box_with(state, true, "hetzner")
}

/// "a chat may install system packages in a rented box, not on the owner's own machine"
#[rt::test]
async fn a_chat_may_install_system_packages_in_a_rented_box_not_on_the_owners_own_machine() {
    for (provider, system_packages) in [("hetzner", true), ("byo", false)] {
        let f = Fixture::new(in_box_with("ready", true, provider)).await;
        f.create(json!({})).await.unwrap();
        assert_eq!(f.created.borrow()[0]["box"]["systemPackages"], json!(system_packages), "{provider}");
        f.cleanup().await;
    }
}

/// "a chat closed while its box is away is deleted on the host once the box connects"
#[rt::test]
async fn a_chat_closed_while_its_box_is_away_is_deleted_on_the_host_once_the_box_connects() {
    let f = Fixture::new(in_box("ready")).await;
    f.delete_status.set(500);
    let next = || {
        let next = Deferred::new();
        f.next_delete.replace(next.clone());
        next.promise()
    };
    let tab = f.create(json!({})).await.unwrap();
    let deleted = next();
    f.service.chat.close(&tab.id);
    f.service.delete_thread(&tab.id);
    deleted.await;
    // Settles the refusal, and asks again: still refused.
    f.service.replay_pending_thread_deletes().await;
    assert_eq!(f.service.chat.pending_thread_deletes(), [tab.id.clone()]);
    assert_eq!(f.deletes.get(), 2);

    f.delete_status.set(200);
    let deleted = next();
    f.links.emit(&("box-1".to_owned(), true));
    deleted.await;
    f.service.replay_pending_thread_deletes().await;
    assert_eq!(f.deletes.get(), 3);
    assert!(f.service.chat.pending_thread_deletes().is_empty());
    f.cleanup().await;
}

/// "a chat of a box project tells the host where its CLI runs: relay socket, the box's facts, its tooling"
#[rt::test]
async fn a_chat_of_a_box_project_tells_the_host_where_its_cli_runs_relay_socket_the_boxs_facts_its_tooling() {
    let f = Fixture::new(in_box("ready")).await;
    f.create(json!({})).await.unwrap();
    let launch = f.created.borrow()[0]["box"].clone();
    assert_eq!(launch["boxId"], "box-1");
    assert_eq!(launch["socketPath"], box_socket_path(f.host.dir.path(), "box-1").as_str());
    assert_eq!(launch["sys"]["agentPath"], "/usr/local/bin/orq-agent");
    assert_eq!(launch["paths"], json!({ "kind": "identity" }));
    assert_eq!(launch["tooling"]["pathPrepend"], json!(["/var/lib/orq-agent/tools/bin"]));
    // A host project's chat carries none.
    f.create(json!({ "projectPath": "/w/host", "cwd": "/w/host" })).await.unwrap();
    assert!(f.created.borrow()[1].get("box").is_none());
    f.cleanup().await;
}

/// "a box chat is refused, and no tab is created, for the System account, an old host, an unconnected or destroyed box"
#[rt::test]
async fn a_box_chat_is_refused_and_no_tab_is_created_for_the_system_account_an_old_host_an_unconnected_or_destroyed_box() {
    let cases = [
        (in_box("ready"), true, json!({ "accountId": "system" }), "BOX_SYSTEM_ACCOUNT"),
        (in_box("ready"), false, json!({}), "COMMAND_REJECTED"),
        (in_box_with("provisioning", false, "hetzner"), true, json!({}), "BOX_NOT_READY"),
        (in_box("destroyed"), true, json!({}), "BOX_DESTROYED"),
    ];
    for (locate, boxes_capability, extra, code) in cases {
        let f = Fixture::with(locate, boxes_capability).await;
        assert_refused(f.create(extra).await, code);
        assert_eq!(f.created.borrow().len(), 0);
        assert_eq!(f.service.chat.records().len(), 0);
        f.cleanup().await;
    }
}

/// "a turn in a chat whose box was destroyed since is refused (409), never forwarded to wait for a CLI that cannot start"
#[rt::test]
async fn a_turn_in_a_chat_whose_box_was_destroyed_since_is_refused_409_never_forwarded_to_wait_for_a_cli_that_cannot_start() {
    let state = Rc::new(Cell::new("ready"));
    let now = state.clone();
    let f = Fixture::new(Rc::new(move |path| in_box(now.get())(path))).await;
    let app = Fastify::new(FastifyOptions::default());
    register_agent_chat_routes(&app, f.service.route_deps());
    let tab = f.create(json!({})).await.unwrap();
    let post = |url: String, body: Value| {
        let app = app.clone();
        async move { app.inject(Inject::post(url).payload(body)).await.unwrap() }
    };
    let turn = |command_id: &str| post(agent_chat_routes::turn(&tab.id), json!({ "commandId": command_id, "input": "hello" }));
    assert_eq!(turn("6b0f7a4c-1d2e-4f3a-9b8c-7d6e5f4a3b21").await.status_code, 200, "a live box's chat is forwarded");
    state.set("destroyed");
    let refused = turn("6b0f7a4c-1d2e-4f3a-9b8c-7d6e5f4a3b22").await;
    assert_eq!(refused.status_code, 409);
    let body = refused.json().unwrap()["error"].clone();
    assert_eq!(body["code"], "COMMAND_REJECTED");
    assert!(body["message"].as_str().unwrap().contains("box was destroyed"));
    let compact = post(agent_chat_routes::compact(&tab.id), json!({ "commandId": "6b0f7a4c-1d2e-4f3a-9b8c-7d6e5f4a3b23" })).await;
    assert_eq!(compact.status_code, 409);
    // Reading the chat (and other commands) stays possible.
    let interrupt = post(agent_chat_routes::interrupt(&tab.id), json!({ "commandId": "6b0f7a4c-1d2e-4f3a-9b8c-7d6e5f4a3b24" })).await;
    assert_ne!(interrupt.status_code, 409);
    app.close().await.unwrap();
    f.cleanup().await;
}

/// "a session-tool call from a Windows box chat carries the box's path map (from its record while it is not connected); a POSIX box or host chat
/// carries none"
#[rt::test]
async fn a_session_tool_call_from_a_windows_box_chat_carries_the_boxs_path_map_a_posix_box_or_host_chat_carries_none() {
    let map = box_path_map_for(BoxOs::Win32);
    let windows: Rc<dyn BoxConnection> = local_box_connection(LocalBoxConnectionOptions {
        box_id: Some("box-1".into()),
        sys: BoxSysInfoOverrides { os: Some(BoxOs::Win32), ..Default::default() },
        paths: Some(map.clone()),
        ..Default::default()
    });
    let record = StoredBox { state: "ready".into(), kind: "windows".into(), ..Default::default() };
    let location = Rc::new(RefCell::new(located(record.clone(), Some(windows))));
    let current = location.clone();
    let f = Fixture::new(Rc::new(move |path| {
        if path.starts_with("/w/boxed") { current.borrow().clone() } else { in_box("ready")(path) }
    }))
    .await;
    let tab = f.create(json!({})).await.unwrap();
    let thread = |id: &str| f.service.session_tool_thread(id).unwrap();
    assert_eq!(thread(&tab.id).box_paths, Some(map.clone()));
    location.replace(located(record, None));
    assert_eq!(thread(&tab.id).box_paths, Some(map), "a dropped box still maps its chat's paths");
    location.replace(in_box("ready")("/w/boxed"));
    assert_eq!(thread(&tab.id).box_paths, None, "a POSIX box's paths are the host's");
    assert_eq!(thread(&tab.id).project_box_id.as_deref(), Some("box-1"), "a POSIX box's chat still says which box it runs in");
    let host = f.create(json!({ "projectPath": "/w/host", "cwd": "/w/host" })).await.unwrap();
    assert_eq!(thread(&host.id).box_paths, None);
    assert_eq!(thread(&host.id).project_box_id, None);
    f.cleanup().await;
}

type Calls = Rc<RefCell<Vec<String>>>;

struct FakeSync(Calls);
#[async_trait(?Send)]
impl BoxConfigSync for FakeSync {
    async fn ensure_synced(&self, box_id: &str, scope: &BoxSyncScope, _signal: AbortSignal, _options: BoxEnsureSyncedOptions) -> Result<()> {
        let thread_id = scope.thread_id.as_deref().unwrap_or("null");
        self.0.borrow_mut().push(format!("ensureSynced {box_id} {} {} {thread_id}", scope.agent.as_str(), scope.config_roots.join(",")));
        Ok(())
    }
    fn watch(&self, _box_id: &str, _scope: &BoxSyncScope) -> Result<Subscription> {
        Ok(Subscription::new(|| {}))
    }
    async fn turn_ended(&self, box_id: &str, thread_id: &str) -> Result<()> {
        self.0.borrow_mut().push(format!("turnEnded {box_id} {thread_id}"));
        Ok(())
    }
    fn turn_started(&self, box_id: &str, thread_id: &str) -> Result<()> {
        self.0.borrow_mut().push(format!("turnStarted {box_id} {thread_id}"));
        Ok(())
    }
}

/// A sync without the optional `turn_started`.
struct BareSync;
#[async_trait(?Send)]
impl BoxConfigSync for BareSync {
    async fn ensure_synced(&self, _box_id: &str, _scope: &BoxSyncScope, _signal: AbortSignal, _options: BoxEnsureSyncedOptions) -> Result<()> {
        Ok(())
    }
    fn watch(&self, _box_id: &str, _scope: &BoxSyncScope) -> Result<Subscription> {
        Ok(Subscription::new(|| {}))
    }
    async fn turn_ended(&self, _box_id: &str, _thread_id: &str) -> Result<()> {
        Ok(())
    }
}

struct FakeTranscripts(Calls);
#[async_trait(?Send)]
impl BoxTranscriptSync for FakeTranscripts {
    async fn push_for_resume(&self, box_id: &str, request: &BoxTranscriptRequest, _signal: AbortSignal) -> Result<()> {
        self.0.borrow_mut().push(format!("pushForResume {box_id} {}", request.session_ref.as_deref().unwrap_or("null")));
        Ok(())
    }
    async fn pull_after_turn(&self, box_id: &str, request: &BoxTranscriptRequest, _signal: AbortSignal) -> Result<()> {
        if request.session_ref.as_deref() == Some("fails") {
            return Err(Error::new("the box is gone").with_code("BOX_NOT_READY"));
        }
        self.0.borrow_mut().push(format!("pullAfterTurn {box_id} {}", request.session_ref.as_deref().unwrap_or("null")));
        Ok(())
    }
}

fn sync_app(sync: Rc<dyn BoxConfigSync>, calls: &Calls) -> Fastify {
    let app = Fastify::new(FastifyOptions::default());
    register_box_host_routes(&app, BoxHostRoutesDeps {
        authorize_host: Rc::new(|value| value == Some(agent_host_auth_value("host-token").as_str())),
        sync,
        transcripts: Rc::new(FakeTranscripts(calls.clone())),
        logger: None,
    });
    app
}

async fn post_sync(app: &Fastify, body: Value, token: &str) -> InjectResponse {
    let request = Inject::post(daemon_routes_for_host::BOX_SYNC).header("authorization", agent_host_auth_value(token)).payload(body);
    app.inject(request).await.unwrap()
}

/// "the agent host's box sync route: its bearer only, field-wise bodies, each op to its seam"
#[rt::test]
async fn the_agent_hosts_box_sync_route_its_bearer_only_field_wise_bodies_each_op_to_its_seam() {
    let calls = Calls::default();
    let app = sync_app(Rc::new(FakeSync(calls.clone())), &calls);
    let status = async |body: Value, token: &str| post_sync(&app, body, token).await.status_code;
    let good = "host-token";
    assert_eq!(status(json!({ "op": "turnEnded", "boxId": "b1", "threadId": "t1" }), "other").await, 401);
    let scope = json!({ "agent": "claude", "configRoots": ["relative"], "threadId": null });
    assert_eq!(status(json!({ "op": "ensureSynced", "boxId": "b1", "scope": scope }), good).await, 400);
    let scope = json!({ "agent": "claude", "configRoots": ["/a/home"], "threadId": "t1" });
    assert_eq!(status(json!({ "op": "ensureSynced", "boxId": "b1", "scope": scope }), good).await, 204);
    let transcript = json!({ "agent": "claude", "configRoot": "/a/home", "cwd": "/w/p", "sessionRef": "s1" });
    assert_eq!(status(json!({ "op": "pushForResume", "boxId": "b1", "transcript": transcript }), good).await, 204);
    assert_eq!(status(json!({ "op": "turnStarted", "boxId": "b1", "threadId": "t1" }), good).await, 204);
    assert_eq!(status(json!({ "op": "turnStarted", "boxId": "b1", "threadId": "" }), good).await, 400);
    assert_eq!(status(json!({ "op": "turnStarted", "boxId": "b1" }), good).await, 400);
    assert_eq!(status(json!({ "op": "turnStarted", "boxId": "b1", "threadId": "t1" }), "other").await, 401);
    assert_eq!(status(json!({ "op": "pullAfterTurn", "boxId": "b1", "transcript": transcript }), good).await, 204);
    assert_eq!(status(json!({ "op": "turnEnded", "boxId": "b1", "threadId": "t1" }), good).await, 204);
    let mut failing = transcript;
    failing["sessionRef"] = json!("fails");
    let failed = post_sync(&app, json!({ "op": "pullAfterTurn", "boxId": "b1", "transcript": failing }), good).await;
    assert_eq!(failed.status_code, 409);
    assert_eq!(failed.json().unwrap()["code"], "BOX_NOT_READY");
    let expected =
        ["ensureSynced b1 claude /a/home t1", "pushForResume b1 s1", "turnStarted b1 t1", "pullAfterTurn b1 s1", "turnEnded b1 t1"];
    assert_eq!(*calls.borrow(), expected);
    app.close().await.unwrap();
}

/// "the box sync route's turnStarted: a sync without the optional hook still answers 204"
#[rt::test]
async fn the_box_sync_routes_turn_started_a_sync_without_the_optional_hook_still_answers_204() {
    let app = sync_app(Rc::new(BareSync), &Calls::default());
    let answer = post_sync(&app, json!({ "op": "turnStarted", "boxId": "b1", "threadId": "t1" }), "host-token").await;
    assert_eq!(answer.status_code, 204);
    app.close().await.unwrap();
}
