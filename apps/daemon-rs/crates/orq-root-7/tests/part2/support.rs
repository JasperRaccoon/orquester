//! What these tests share: one app of `create_server` over partial services, driven through `inject`. Nothing here reaches the live
//! daemon.
use async_trait::async_trait;
use fastify::{Fastify, Inject, InjectResponse};
use indexmap::IndexSet;
use mcp_sdk::types::CallToolResult;
use orq_agent_chat_2::agent_chat::host_client::{AgentHostClient, AgentHostClientOptions};
use orq_agent_chat_3::agent_chat::proxy_routes::AgentChatRouteDeps;
use orq_agent_chat_3::agent_chat::visual_urls::create_visual_url_signer;
use orq_api_5::api_pkg::{AgentAccountsResponse, AgentEventRequest, CreateSessionRequest, RegistryResponse, SessionActivity, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::{AgentAdapterId, DaemonConfig, create_default_client_config, create_default_daemon_config};
use orq_desktops_1::desktops::manager::{
    DesktopManager, DesktopManagerOptions, DesktopTmux, NewServiceSessionOptions, NewServiceWindowOptions, ServiceWindow,
};
use orq_knowledge_1::knowledge::settings::{KnowledgeSettingsAccount, KnowledgeSettingsAccounts};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_6::mcp::daemon_api::{InjectDaemonApi, InjectDaemonApiOptions};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalPort, ThreadCaller, ToolCaller};
use orq_root_3::broadcaster::Broadcaster;
use orq_root_6::sessions::{ISessionManager, RenameSessionOptions, SessionLifecycle};
use orq_root_7::daemon_index::{
    AgentAccountHomes, BrowserTabs, CreateServerOptions, GitAccounts, RegistryRoutes, ResolvedPaths, ServerMode, Services, create_server,
};
use orq_session_profiles_1::session_profiles::store::{SessionProfileReader, StoredSessionProfile, StoredSessionProfileList};
use rt::abort::AbortSignal;
use rt::env::Env;
use rt::events::Subscription;
use rt::fs::{MkdirOptions, sync};
use rt::json::{Value, from_value, to_value};
use rt::testing::{TempDir, temp_dir};
use rt::{Error, Result};
use std::cell::RefCell;
use std::rc::Rc;

pub const USERNAME: &str = "admin";
/// Only a session token authenticates; the hash just turns remote auth on.
pub const PASSWORD_HASH: &str = "$2a$12$0123456789012345678901uFAKEfakeFAKEfakeFAKEfa";

pub const LOCAL: CreateServerOptions = CreateServerOptions::new(false, ServerMode::Local);
pub const REMOTE: CreateServerOptions = CreateServerOptions::new(true, ServerMode::Remote);

/// `assert.match(text, pattern)`.
#[macro_export]
macro_rules! assert_matches_re {
    ($text:expr, $pattern:expr) => {{
        let text = &$text;
        let text: &str = text.as_ref();
        assert!(rt::re!($pattern).test(text), "{} does not match {text}", $pattern);
    }};
}

/// Every path the routes read, under `root`.
pub fn resolved_under(root: &str) -> ResolvedPaths {
    ResolvedPaths {
        base_dir: root.to_owned(),
        daemon_dir: root.to_owned(),
        workspaces_meta_file: format!("{root}/workspaces.json"),
        app_config_file: format!("{root}/app.json"),
        workspaces_dir: RefCell::new(root.to_owned()),
        fs_root: RefCell::new(root.to_owned()),
        ..ResolvedPaths::default()
    }
}

/// `createServer` over `services`, with a password configured and its log thrown away. A shared `resolved` stays the test's to change, as
/// `PUT /api/config/daemon` does.
pub fn server_with(config: DaemonConfig, resolved: impl Into<Rc<ResolvedPaths>>, services: Services, options: CreateServerOptions) -> Fastify {
    let client = create_default_client_config("/nonexistent-orquester-test/daemon.sock").unwrap();
    create_server(Rc::new(RefCell::new(config)), resolved.into(), Rc::new(client), Rc::new(|_| {}), Rc::new(services), options)
}

/// The default config with a username and a password hash.
pub fn config() -> DaemonConfig {
    let mut config = create_default_daemon_config(&Env::default()).unwrap();
    config.transports.http.username = USERNAME.to_owned();
    config.transports.http.password_hash = Some(PASSWORD_HASH.to_owned());
    config
}

/// [`server_with`] over every path under `root`.
pub fn server(root: &str, services: Services, options: CreateServerOptions) -> Fastify {
    server_with(config(), resolved_under(root), services, options)
}

/// The paths of a daemon in `<root>/daemon` with its workspaces in `<root>/workspaces`.
pub fn resolved_split(root: &str) -> ResolvedPaths {
    ResolvedPaths {
        daemon_dir: format!("{root}/daemon"),
        workspaces_meta_file: format!("{root}/daemon/workspaces.json"),
        workspaces_dir: RefCell::new(format!("{root}/workspaces")),
        fs_root: RefCell::new(format!("{root}/workspaces")),
        ..ResolvedPaths::default()
    }
}

/// `app.inject({ method, url })`.
pub async fn call(app: &Fastify, method: &str, url: &str) -> InjectResponse {
    app.inject(Inject::new(method, url)).await.unwrap()
}

/// `app.inject({ method, url, payload })`.
pub async fn send(app: &Fastify, method: &str, url: &str, payload: Value) -> InjectResponse {
    app.inject(Inject::new(method, url).json(&payload)).await.unwrap()
}

/// `response.json()`.
#[track_caller]
pub fn body(response: &InjectResponse) -> Value {
    response.json().unwrap()
}

/// A session summary: `fields` over a running terminal.
pub fn session(fields: Value) -> SessionSummary {
    let mut summary = serde_json::json!({
        "id": "s", "kind": "shell", "refId": "sh", "title": "", "projectPath": "", "cwd": "", "cols": 0, "rows": 0,
        "status": "running", "order": 0, "createdAt": ""
    });
    summary.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    from_value(summary).unwrap()
}

/// Terminal sessions without a PTY: the tabs a test lists, and the one summary every launch answers.
pub struct InertSessions {
    lifecycle: SessionLifecycle,
    created: Option<SessionSummary>,
    rows: Vec<SessionSummary>,
}
impl InertSessions {
    /// Every launch answers `summary`.
    pub fn creating(summary: SessionSummary) -> Rc<Self> {
        Rc::new(Self { lifecycle: SessionLifecycle::default(), created: Some(summary), rows: Vec::new() })
    }
    /// The tabs there are.
    pub fn listing(rows: Vec<SessionSummary>) -> Rc<Self> {
        Rc::new(Self { lifecycle: SessionLifecycle::default(), created: None, rows })
    }
}

#[async_trait(?Send)]
impl ISessionManager for InertSessions {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, _req: CreateSessionRequest) -> Result<SessionSummary> {
        self.created.clone().ok_or_else(|| Error::new("no session is made here"))
    }
    fn list(&self, _project_path: Option<&str>) -> Vec<SessionSummary> {
        self.rows.clone()
    }
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.rows.iter().find(|row| row.id == id).cloned()
    }
    async fn scrollback(&self, _id: &str) -> String {
        String::new()
    }
    fn buffer(&self, _id: &str) -> String {
        String::new()
    }
    fn activity(&self, _id: &str) -> Option<SessionActivity> {
        None
    }
    fn agent_event(&self, _id: &str, _req: &AgentEventRequest) -> bool {
        false
    }
    fn input(&self, _id: &str, _data: &str) {}
    fn resize(&self, _id: &str, _cols: i64, _rows: i64) {}
    fn rename(&self, _id: &str, _title: &str, _opts: RenameSessionOptions) -> Option<SessionSummary> {
        None
    }
    fn reorder(&self, _project_path: &str, _ids: &[String]) {}
    fn close(&self, _id: &str) -> bool {
        false
    }
    fn close_by_project_prefix(&self, _prefix: &str) {}
    fn subscribe(&self, _id: &str, _on_output: Rc<dyn Fn(&str)>, _on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        Subscription::new(|| ())
    }
    fn shutdown(&self) {}
    fn close_all(&self) {}
    async fn reattach(&self) -> Result<()> {
        Ok(())
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        IndexSet::new()
    }
    fn persist_index_now(&self) {}
}

/// No agent account, for the Knowledge Graph's settings.
pub struct NoAccounts;
impl KnowledgeSettingsAccounts for NoAccounts {
    fn accounts(&self) -> Vec<KnowledgeSettingsAccount> {
        Vec::new()
    }
}

/// No Agent Profile.
pub struct NoProfiles;
#[async_trait(?Send)]
impl SessionProfileReader for NoProfiles {
    async fn list(&self) -> Result<StoredSessionProfileList> {
        Ok(StoredSessionProfileList::default())
    }
    async fn read(&self, _profile_id: &str) -> Result<StoredSessionProfile> {
        Err(Error::new("no profiles"))
    }
}

/// What a method a stub does not have throws in TS.
pub fn unasked<T>() -> Result<T> {
    Err(Error::type_error("not a function of this stub"))
}

/// The chat proxy routes over a healthy host nobody can reach, no chat, and nothing else.
pub fn chat_route_deps() -> AgentChatRouteDeps {
    let no_host = AgentHostClientOptions { socket_path: "/nonexistent-orquester-test/host.sock".into(), token: Rc::new(|| None) };
    AgentChatRouteDeps {
        client: Rc::new(AgentHostClient::new(no_host)),
        is_host_healthy: Rc::new(|| true),
        chat_session: Rc::new(|_| None),
        host_instance_id: None,
        note_seq: Rc::new(|_, _| {}),
        agent_run_refusal: None,
        switch_account: Rc::new(|_, _| Box::pin(async { unasked() })),
        command_refusal: None,
        switch_profile: None,
        profile_catalog: None,
        restart_host: Rc::new(|| Box::pin(async { unasked() })),
        host_status: None,
        on_providers_changed: Rc::new(|_| {}),
        managed_accounts: None,
        attachment_path: Rc::new(|_, _| Box::pin(async { Ok(None) })),
        send_attachment: Rc::new(|_, _| Box::pin(async { unasked() })),
        visual_urls: create_visual_url_signer(),
        on_stop_command: None,
        before_stop_command: None,
        logger: None,
    }
}

/// No registry entry.
pub struct EmptyRegistry;
#[async_trait(?Send)]
impl RegistryRoutes for EmptyRegistry {
    fn list(&self) -> RegistryResponse {
        RegistryResponse::default()
    }
}

/// No managed agent account.
pub struct NoAgentAccounts;
#[async_trait(?Send)]
impl AgentAccountHomes for NoAgentAccounts {
    fn list(&self) -> Result<AgentAccountsResponse> {
        Ok(AgentAccountsResponse::default())
    }
}

/// No git account to unbind.
struct NoGitAccounts;
#[async_trait(?Send)]
impl GitAccounts for NoGitAccounts {}

/// A project has no browser tabs to close.
struct NoBrowsers;
#[async_trait(?Send)]
impl BrowserTabs for NoBrowsers {
    async fn close_for_project(self: Rc<Self>, _paths: &[&str]) -> Result<()> {
        Ok(())
    }
}

/// No tmux: no desktop is made, found or closed.
struct NoTmux;
#[async_trait(?Send)]
impl DesktopTmux for NoTmux {
    async fn new_service_session(&self, _opts: NewServiceSessionOptions) -> Result<()> {
        unasked()
    }
    async fn new_service_window(&self, _opts: NewServiceWindowOptions) -> Result<()> {
        unasked()
    }
    async fn list_service_sessions(&self, _prefix: &str) -> Result<Vec<String>> {
        unasked()
    }
    async fn list_service_windows(&self, _session: &str) -> Result<Vec<ServiceWindow>> {
        unasked()
    }
    async fn kill_service_session(&self, _name: &str) -> Result<()> {
        unasked()
    }
}

/// The services the project and workspace delete routes cascade to, with nothing to close; `root` is a temp directory.
pub fn delete_cascades(root: &str) -> Services {
    let status = Rc::new(|| Box::pin(async { unasked() }) as rt::LocalBoxFuture<'static, _>);
    let desktops = DesktopManager::new(DesktopManagerOptions::new(root, format!("{root}/desktops.json"), Rc::new(NoTmux), status));
    Services {
        sessions: Some(InertSessions::listing(Vec::new())),
        browsers: Some(Rc::new(NoBrowsers)),
        desktops: Some(desktops),
        accounts: Some(Rc::new(NoGitAccounts)),
        ..Services::default()
    }
}

/// `n` macrotask turns. Nothing sleeps.
pub async fn ticks(n: usize) {
    for _ in 0..n {
        rt::promise::after_microtasks(8).await;
    }
}

/// `realpath(mkdtemp(prefix))` with `dirs` in it, gone with the test.
pub struct Root {
    _dir: TempDir,
    pub path: String,
}
impl Root {
    pub fn new(prefix: &str, dirs: &[&str]) -> Self {
        let dir = temp_dir(prefix);
        let path = sync::realpath(dir.path()).unwrap();
        let root = Self { _dir: dir, path };
        for sub in dirs {
            root.mkdir(sub);
        }
        root
    }
    pub fn join(&self, relative: &str) -> String {
        format!("{}/{relative}", self.path)
    }
    pub fn mkdir(&self, relative: &str) {
        sync::mkdir(&self.join(relative), MkdirOptions::RECURSIVE).unwrap();
    }
}

/// The daemon's own client of `app`, over the sandbox `workspaces`; nothing else is wired.
pub fn inject_api(app: &Fastify, workspaces: &str) -> Rc<InjectDaemonApi> {
    InjectDaemonApi::new(InjectDaemonApiOptions::new(app, Rc::new(Broadcaster::new()), workspaces, workspaces))
}

/// A Claude chat `me` of `project` (`<root>/<workspace>/<name>`; "" is none) in `mode`.
pub fn chat_of(project: &str, title: &str, mode: RuntimeMode) -> ThreadCaller {
    ThreadCaller {
        thread_id: "me".into(),
        title: title.into(),
        project_path: project.into(),
        workspace: project.rsplit('/').nth(1).unwrap_or_default().into(),
        cwd: if project.is_empty() { "/".into() } else { project.into() },
        box_paths: None,
        project_box_id: None,
        agent_id: AgentAdapterId::Claude,
        call_id: "c1".into(),
        runtime_mode: mode,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    }
}

/// One tool call through the executor, its cards answered by `port`: external for no `caller`, with a signal nothing aborts.
pub async fn execute(api: &Rc<dyn DaemonApi>, port: &Rc<FakeApprovalPort>, caller: Option<&ThreadCaller>, name: &str, args: Value) -> CallToolResult {
    let deps = ExecutorDeps { approvals: Some(Some(port.clone() as Rc<dyn ApprovalPort>)), ..Default::default() };
    let caller = caller.map_or(ToolCaller::External, |chat| chat.clone().into());
    let env = CallEnv { caller, api: api.clone(), signal: AbortSignal::never(), principal: None };
    execute_tool_call(&deps, ToolCall::new(name, args), env).await
}

/// `result.structuredContent`, null when it has none.
pub fn content(result: &CallToolResult) -> Value {
    result.structured_content.clone().map_or(Value::Null, Value::Object)
}

/// The structured content of a result that is no refusal.
#[track_caller]
pub fn ok(result: &CallToolResult) -> Value {
    let content = content(result);
    assert_ne!(result.is_error, Some(true), "{content}");
    content
}

/// Checks the refusal's code; its message.
#[track_caller]
pub fn refused(result: &CallToolResult, code: &str) -> String {
    let content = content(result);
    assert_eq!(result.is_error, Some(true), "not refused: {content}");
    assert_eq!(content["code"], code, "{content}");
    content["message"].as_str().unwrap().to_owned()
}

/// The nth card opened, as JSON.
#[track_caller]
pub fn card(port: &FakeApprovalPort, nth: usize) -> Value {
    to_value(port.cards.borrow().get(nth).expect("a card"))
}

pub fn cards(port: &FakeApprovalPort) -> usize {
    port.cards.borrow().len()
}

/// Whether one of the card's sections of `kind` passes `test`.
pub fn has_section(card: &Value, kind: &str, test: impl Fn(&Value) -> bool) -> bool {
    card["sections"].as_array().unwrap().iter().any(|section| section["kind"] == kind && test(section))
}

/// The entries of a list.
#[track_caller]
pub fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

/// One string field of each entry of a list.
pub fn pluck(entries: &Value, key: &str) -> Vec<String> {
    list(entries).iter().map(|entry| text_of(entry, key)).collect()
}

/// A string field, "" when it is no string.
pub fn text_of(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

/// `{ ...value, ...patch }`.
pub fn with(mut value: Value, patch: Value) -> Value {
    rt::json::spread(value.as_object_mut().unwrap(), &patch);
    value
}
