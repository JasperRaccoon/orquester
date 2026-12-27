//! What these tests share: one app of `create_server` over partial services, driven through `inject`, and terminal sessions without a PTY.
//! Nothing here reaches the live daemon.
use async_trait::async_trait;
use fastify::{Fastify, Inject, InjectResponse, LogStream};
use indexmap::IndexSet;
use orq_api_5::api_pkg::{AgentEventRequest, CreateSessionRequest, SessionActivity, SessionSummary};
use orq_config_3::config_pkg::{DaemonConfig, create_default_client_config, create_default_daemon_config};
use orq_root_6::sessions::{ISessionManager, RenameSessionOptions, SessionLifecycle};
use orq_root_7::daemon_index::{CreateServerOptions, ResolvedPaths, ServerMode, Services, create_server};
use rt::env::Env;
use rt::events::Subscription;
use rt::json::{Value, from_value};
use rt::{LocalBoxFuture, Result};
use std::cell::RefCell;
use std::rc::Rc;

pub const USERNAME: &str = "admin";
/// Only a session token authenticates; the hash just turns remote auth on.
pub const PASSWORD_HASH: &str = "$2a$12$0123456789012345678901uFAKEfakeFAKEfakeFAKEfa";

pub const LOCAL: CreateServerOptions = CreateServerOptions::new(false, ServerMode::Local);
pub const REMOTE: CreateServerOptions = CreateServerOptions::new(true, ServerMode::Remote);

/// The default config with a username and a password hash.
pub fn config() -> DaemonConfig {
    let mut config = create_default_daemon_config(&Env::default()).unwrap();
    config.transports.http.username = USERNAME.to_owned();
    config.transports.http.password_hash = Some(PASSWORD_HASH.to_owned());
    config
}

/// The paths of a daemon whose file sandbox is `workspaces_dir`.
pub fn resolved(daemon_dir: &str, workspaces_dir: &str) -> ResolvedPaths {
    ResolvedPaths {
        daemon_dir: daemon_dir.to_owned(),
        workspaces_dir: RefCell::new(workspaces_dir.to_owned()),
        workspaces_meta_file: format!("{daemon_dir}/workspaces.json"),
        fs_root: RefCell::new(workspaces_dir.to_owned()),
        ..ResolvedPaths::default()
    }
}

/// `createServer` over `services`, its log thrown away.
pub fn server(resolved: ResolvedPaths, services: Services, options: CreateServerOptions) -> Fastify {
    server_with(Rc::new(RefCell::new(config())), Rc::new(resolved), Rc::new(|_| {}), Rc::new(services), options)
}
/// `createServer` over parts a test shares between two apps, or reads back.
pub fn server_with(config: Rc<RefCell<DaemonConfig>>, resolved: Rc<ResolvedPaths>, log: LogStream, services: Rc<Services>, options: CreateServerOptions) -> Fastify {
    let client = create_default_client_config("/nonexistent-orquester-test/daemon.sock").unwrap();
    create_server(config, resolved, Rc::new(client), log, services, options)
}

/// `app.inject({ method, url })`.
pub async fn call(app: &Fastify, method: &str, url: &str) -> InjectResponse {
    app.inject(Inject::new(method, url)).await.unwrap()
}

/// `app.inject({ method, url, payload })`.
pub async fn send(app: &Fastify, method: &str, url: &str, payload: &Value) -> InjectResponse {
    app.inject(Inject::new(method, url).json(payload)).await.unwrap()
}

/// `encodeURIComponent(path)`.
pub fn q(path: &str) -> String {
    rt::uri::encode_uri_component(path)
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

/// The terminal sessions as the routes see them: the ones a test lists, and what it closed.
#[derive(Default)]
pub struct FakeSessions {
    pub lifecycle: SessionLifecycle,
    pub rows: Vec<SessionSummary>,
    pub live: IndexSet<String>,
    /// What `close_by_project_prefix` was given.
    pub closed: RefCell<Vec<String>>,
    pub on_create: Option<Rc<dyn Fn(CreateSessionRequest) -> SessionSummary>>,
    pub on_scrollback: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, String>>>,
    pub on_subscribe: Option<Rc<dyn Fn() -> Subscription>>,
}

#[async_trait(?Send)]
impl ISessionManager for FakeSessions {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary> {
        Ok(self.on_create.as_ref().expect("no terminal is made here")(req))
    }
    fn list(&self, _project_path: Option<&str>) -> Vec<SessionSummary> {
        self.rows.clone()
    }
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.rows.iter().find(|row| row.id == id).cloned()
    }
    async fn scrollback(&self, _id: &str) -> String {
        match &self.on_scrollback {
            Some(scrollback) => scrollback().await,
            None => String::new(),
        }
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
    fn close_by_project_prefix(&self, prefix: &str) {
        self.closed.borrow_mut().push(prefix.to_owned());
    }
    fn subscribe(&self, _id: &str, _on_output: Rc<dyn Fn(&str)>, _on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        self.on_subscribe.as_ref().map_or_else(|| Subscription::new(|| ()), |subscribe| subscribe())
    }
    fn shutdown(&self) {}
    fn close_all(&self) {}
    async fn reattach(&self) -> Result<()> {
        Ok(())
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        self.live.clone()
    }
    fn persist_index_now(&self) {}
}
