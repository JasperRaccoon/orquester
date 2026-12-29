//! What both groups of `create_server` tests start from: the default config with a password, the two transports, one request and terminal
//! sessions without a PTY.
use async_trait::async_trait;
use fastify::{Fastify, Inject, InjectResponse};
use indexmap::IndexSet;
use orq_api_5::api_pkg::{AgentEventRequest, CreateSessionRequest, SessionActivity, SessionSummary};
use orq_config_3::config_pkg::{DaemonConfig, create_default_daemon_config};
use orq_root_6::sessions::{ISessionManager, RenameSessionOptions, SessionLifecycle};
use orq_root_7::daemon_index::{CreateServerOptions, ServerMode};
use rt::env::Env;
use rt::events::Subscription;
use rt::json::{Value, from_value};
use rt::{Error, LocalBoxFuture, Result};
use std::cell::RefCell;
use std::rc::Rc;

pub const USERNAME: &str = "admin";
/// Only a session token authenticates; the hash just turns remote auth on.
pub const PASSWORD_HASH: &str = "$2a$12$0123456789012345678901uFAKEfakeFAKEfakeFAKEfa";

pub const LOCAL: CreateServerOptions = CreateServerOptions::new(ServerMode::Local);
pub const REMOTE: CreateServerOptions = CreateServerOptions::new(ServerMode::Remote);

/// The default config with a username and a password hash.
pub fn config() -> DaemonConfig {
    let mut config = create_default_daemon_config(&Env::default()).unwrap();
    config.transports.http.username = USERNAME.to_owned();
    config.transports.http.password_hash = Some(PASSWORD_HASH.to_owned());
    config
}

/// `app.inject({ method, url })`.
pub async fn call(app: &Fastify, method: &str, url: &str) -> InjectResponse {
    app.inject(Inject::new(method, url)).await.unwrap()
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

/// Terminal sessions without a PTY, as the routes see them: the ones a test lists, and what it closed.
#[derive(Default)]
pub struct FakeSessions {
    pub lifecycle: SessionLifecycle,
    pub rows: Vec<SessionSummary>,
    /// What every launch answers; without one a launch fails.
    pub created: Option<SessionSummary>,
    pub live: IndexSet<String>,
    /// The accounts of terminals without a tab; "acc-ended" is let go of by `release_ended_panes`.
    pub unclaimed: RefCell<IndexSet<String>>,
    /// What `create` and `resize` were given.
    pub launched: RefCell<Vec<CreateSessionRequest>>,
    pub resized: RefCell<Vec<(i64, i64)>>,
    /// What `close_by_project_prefix` was given.
    pub closed: RefCell<Vec<String>>,
    pub on_scrollback: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, String>>>,
    pub on_subscribe: Option<Rc<dyn Fn() -> Subscription>>,
}

impl FakeSessions {
    /// The tabs there are.
    pub fn listing(rows: Vec<SessionSummary>) -> Rc<Self> {
        Rc::new(Self { rows, ..Self::default() })
    }
}

#[async_trait(?Send)]
impl ISessionManager for FakeSessions {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary> {
        self.launched.borrow_mut().push(req);
        self.created.clone().ok_or_else(|| Error::new("no session is made here"))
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
    fn activity(&self, _id: &str) -> Option<SessionActivity> {
        None
    }
    fn agent_event(&self, _id: &str, _req: &AgentEventRequest) -> bool {
        false
    }
    fn input(&self, _id: &str, _data: &str) {}
    fn resize(&self, _id: &str, cols: i64, rows: i64) {
        self.resized.borrow_mut().push((cols, rows));
    }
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
    async fn reattach(&self) -> Result<()> {
        Ok(())
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        self.live.clone()
    }
    fn unclaimed_account_ids(&self) -> IndexSet<String> {
        self.unclaimed.borrow().clone()
    }
    async fn release_ended_panes(&self) {
        self.unclaimed.borrow_mut().shift_remove("acc-ended");
    }
    fn persist_index_now(&self) {}
}
