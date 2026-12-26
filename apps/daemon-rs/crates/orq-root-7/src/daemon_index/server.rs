//! One transport's app over the shared services.
use super::auth_gate::AuthGate;
use super::services::Services;
use fastify::{Fastify, LogStream};
use orq_config_3::config_pkg::{ClientConfig, ConfigVars, DaemonConfig};
use std::cell::RefCell;
use std::rc::Rc;

rt::string_enum! {
    /// Which transport an app serves: the trusted unix socket or remote HTTP.
    pub enum ServerMode { Local = "local", Remote = "remote" }
}

/// Filesystem locations resolved (variables expanded) for this run. Shared by both transports; `PUT /api/config/daemon` moves the three
/// `RefCell` ones in place, so they are read at every use. Route tests fill in what their routes read.
#[derive(Debug, Default)]
pub struct ResolvedPaths {
    /// `<appdir>` itself: every `config_pkg` path helper takes this.
    pub base_dir: String,
    pub daemon_dir: String,
    pub config_path: String,
    /// app.json + remotes.json live under `<appdir>/app` and are shared by clients.
    pub app_config_file: String,
    pub remotes_file: String,
    /// Per-workspace metadata side-table (daemon-side, keyed by workspace name).
    pub workspaces_meta_file: String,
    /// Fixed socket of the dedicated tmux server that owns session PTYs.
    pub tmux_socket: String,
    /// `<appdir>/daemon/sessions.json`: the reattach index.
    pub sessions_index_file: String,
    /// `<appdir>/daemon/browsers.json`: the browser-tab index.
    pub browsers_index_file: String,
    /// `<appdir>/daemon/browser-profiles`: per-project Chromium user-data dirs (0700).
    pub browser_profiles_dir: String,
    /// `<appdir>/daemon/desktops.json`: the desktop-tab index.
    pub desktops_index_file: String,
    /// `<appdir>/daemon/desktops`: per-desktop runtime dirs: sockets, cookies, logs (0700).
    pub desktops_runtime_dir: String,
    /// `<appdir>/daemon/todos.json`: the managed to-do list index.
    pub todos_index_file: String,
    /// `<appdir>/daemon/recent-projects.json`: the shared recent-projects list.
    pub recent_projects_file: String,
    /// `<appdir>/daemon/saved-prompts.json`: the shared saved-prompt library.
    pub saved_prompts_file: String,
    /// `<appdir>/daemon/workflows.json`: automated workflow definitions.
    pub workflows_file: String,
    /// `<appdir>/daemon/workflow-state.json`: schedule/git cursors, account cooldowns.
    pub workflow_state_file: String,
    /// `<appdir>/daemon/workflow-secrets.json`: secret values (0600; names only leave the daemon).
    pub workflow_secrets_file: String,
    /// `<appdir>/daemon/workflow-runs`: one directory per run.
    pub workflow_runs_dir: String,
    /// `<appdir>/daemon/push.json`: Web Push VAPID keypair + subscriptions (0600).
    pub push_config_file: String,
    pub workspaces_dir: RefCell<String>,
    /// `<appdir>/daemon/keys`: per-account SSH keys (created mode 0700).
    pub keys_dir: String,
    /// `<appdir>/daemon/accounts.json`: connected git accounts (daemon-side).
    pub accounts_file: String,
    /// Sandbox root for the /api/fs browser API (default = `workspaces_dir`).
    pub fs_root: RefCell<String>,
    pub logs_dir: RefCell<String>,
    pub vars: ConfigVars,
}

impl ResolvedPaths {
    /// The workspaces root as it is now.
    pub fn workspaces_dir(&self) -> String {
        self.workspaces_dir.borrow().clone()
    }

    /// The file API's sandbox root as it is now.
    pub fn fs_root(&self) -> String {
        self.fs_root.borrow().clone()
    }

    /// The log directory as it is now.
    pub fn logs_dir(&self) -> String {
        self.logs_dir.borrow().clone()
    }
}

/// [`create_server`]'s options.
#[derive(Clone, Debug, PartialEq)]
pub struct CreateServerOptions {
    pub auth_required: bool,
    pub mode: ServerMode,
    /// The live web build's directory (none: this transport serves no web app).
    pub serve_web: Option<String>,
    /// The previous release's web build: the hashed assets the live one lacks.
    pub web_fallback: Option<String>,
}

impl CreateServerOptions {
    /// Those of a transport that serves no web app.
    pub const fn new(auth_required: bool, mode: ServerMode) -> Self {
        Self { auth_required, mode, serve_web: None, web_fallback: None }
    }
}

/// What every route file of one app works with.
#[allow(dead_code)] // until the route bodies land
pub(super) struct ServerContext {
    pub app: Fastify,
    /// The live config, shared with the other transport: a save replaces it in place.
    pub config: Rc<RefCell<DaemonConfig>>,
    pub resolved: Rc<ResolvedPaths>,
    pub client_config: Rc<ClientConfig>,
    pub services: Rc<Services>,
    pub options: CreateServerOptions,
    pub auth: Rc<AuthGate>,
}

#[allow(dead_code)] // until the route bodies land
impl ServerContext {
    /// Record one interaction with a project path. Best-effort and silent: a path outside the fs sandbox, or one that is no project, is not
    /// recorded. The entry keeps the caller's spelling, so it matches `ProjectSummary.path`.
    pub(super) async fn mark_recent_project(&self, path: Option<&str>) {
        let _ = path;
        todo!()
    }

    /// A directory created, renamed or deleted directly under the workspaces root is a workspace change: the plugins and the boxes re-check
    /// the root their preloads bake in. `parent_dir` is a realpath.
    pub(super) async fn notify_workspaces_changed(&self, parent_dir: &str) {
        let _ = parent_dir;
        todo!()
    }

    /// Before a tree is deleted, close the sessions, browser tabs and desktops rooted in it. Sessions store the raw client path, so both
    /// the canonical and the raw form are matched.
    pub(super) async fn close_tree_users(&self, canonical_path: &str, raw_path: &str) -> rt::Result<()> {
        let _ = (canonical_path, raw_path);
        todo!()
    }
}

/// One transport's app: the bearer gate, every route of the API, the WebSockets and, on the remote one, /mcp and the web client. It does
/// not listen. `config` and `resolved` are shared and change in place; `services` may be partial (route tests): a route whose service is
/// absent answers 500, and a route group registered by another module over an absent service is not mounted.
pub fn create_server(
    config: Rc<RefCell<DaemonConfig>>,
    resolved: Rc<ResolvedPaths>,
    client_config: Rc<ClientConfig>,
    log_stream: LogStream,
    services: Rc<Services>,
    options: CreateServerOptions,
) -> Fastify {
    let _ = (config, resolved, client_config, log_stream, services, options);
    // The app and the websocket plugin first (before any child context exists), then, in this order:
    // auth_gate, routes::{config, projects, git_accounts, files, git, system, agent_accounts, sessions, browsers, library, streams, web}.
    todo!()
}
