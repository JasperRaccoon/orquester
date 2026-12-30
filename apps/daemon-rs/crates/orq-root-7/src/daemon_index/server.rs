//! One transport's app over the shared services.
use super::auth_gate::{self, AuthGate};
use super::routes;
use super::services::{Services, present};
use fastify::{Fastify, FastifyOptions, Level, LogStream, LoggerOptions, TrustProxy};
use orq_api_5::api_pkg::STREAM_SOCKET;
use orq_config_3::config_pkg::fs::assert_inside_fs_root;
use orq_config_3::config_pkg::{ClientConfig, ConfigVars, DaemonConfig};
use orq_root_2::devtools::redact_url_tokens;
use rt::path::resolve;
use rt::{Result, fs, json};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// The WebSockets that negotiate compression: text frames, many alike.
const COMPRESSED_SOCKETS: [&str; 2] = ["/ws", STREAM_SOCKET];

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
    /// `<appdir>/daemon/composer-drafts.json`: what each chat's composer holds unsent.
    pub composer_drafts_file: String,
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
    pub mode: ServerMode,
    /// The live web build's directory (none: this transport serves no web app).
    pub serve_web: Option<String>,
    /// The previous release's web build: the hashed assets the live one lacks.
    pub web_fallback: Option<String>,
}

impl CreateServerOptions {
    /// Those of a transport that serves no web app.
    pub const fn new(mode: ServerMode) -> Self {
        Self { mode, serve_web: None, web_fallback: None }
    }
}

/// What every route file of one app works with.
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

impl ServerContext {
    /// Record one interaction with a project path. Best-effort and silent: a path outside the fs sandbox, or one that is no project, is not
    /// recorded. The entry keeps the caller's spelling, so it matches `ProjectSummary.path`.
    pub(super) async fn mark_recent_project(&self, path: Option<&str>) {
        let Some(path) = json::non_empty(path) else { return };
        // Outside the sandbox, or unreadable: nothing to record.
        if assert_inside_fs_root(&self.resolved.fs_root(), path).await.is_ok()
            && let Some(recent_projects) = &self.services.recent_projects
        {
            recent_projects.mark_interacted(&resolve(&[path])).await;
        }
    }

    /// The plugins and the boxes re-check the workspaces root their preloads bake in. Only a root move changes anything.
    pub(super) fn workspaces_changed(&self) {
        if let Some(plugins) = &self.services.plugins {
            plugins.workspaces_changed().detach();
        }
        if let Some(boxes) = &self.services.box_wiring {
            boxes.workspaces_changed();
        }
    }

    /// A directory created, renamed or deleted directly under the workspaces root is a workspace change: the plugins and the boxes re-check
    /// the root their preloads bake in. `parent_dir` is a realpath.
    pub(super) async fn notify_workspaces_changed(&self, parent_dir: &str) {
        let workspaces_dir = self.resolved.workspaces_dir();
        let root = match fs::realpath(&workspaces_dir).await {
            Ok(root) => root,
            Err(_) => resolve(&[&self.resolved.workspaces_dir()]),
        };
        if parent_dir == root {
            self.workspaces_changed();
        }
    }

    /// Before a tree is deleted, close the sessions, browser tabs and desktops rooted in it. Sessions store the raw client path, so both
    /// the canonical and the raw form are matched.
    pub(super) async fn close_tree_users(&self, canonical_path: &str, raw_path: &str) -> Result<()> {
        let sessions = present(&self.services.sessions, "closeByProjectPrefix")?;
        sessions.close_by_project_prefix(canonical_path);
        sessions.close_by_project_prefix(raw_path);
        present(&self.services.browsers, "closeForProject")?.close_for_project(&[canonical_path, raw_path]).await?;
        present(&self.services.desktops, "closeForProject")?.close_for_project(canonical_path).await;
        Ok(())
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
    let app = Fastify::new(FastifyOptions {
        // Remote requests arrive via Caddy on loopback, so trust ONLY the loopback hop: `request.ip()` is then the closest untrusted
        // address, the real client IP Caddy appended to X-Forwarded-For, which the per-IP login throttle keys on. The unix-socket
        // transport has no proxy.
        trust_proxy: if options.mode == ServerMode::Remote { "127.0.0.1".into() } else { TrustProxy::None },
        // The router's default (100) is shorter than an agent profile item id in its URL (`command%3A<64>%2F<64>`,
        // `plugin%3A<name>%40<marketplace>`): such a route would 404. Every handler bounds and validates its own parameters.
        max_param_length: 2048,
        logger: Some(LoggerOptions {
            level: Level::Info,
            stream: Some(log_stream),
            // Strip credentials from request logs: the WS/download ?token= and its percent-encoded form inside the DevTools iframe's
            // ?wss= value.
            req: Some(Rc::new(|request| json!({ "method": request.method(), "url": redact_url_tokens(&request.url()) }))),
            res: None,
        }),
        ..FastifyOptions::default()
    });
    // The websocket plugin first, before any child context exists: a hook added later is copied onto every existing child, so its
    // preClose hook would run once per child.
    // The text channels are compressed; a frame of the others is a JPEG, RFB or audio already compressed or cheap, so their upgrades do not
    // get to negotiate it. This listener is there before the plugin's.
    app.server().on_upgrade(|request, _, _| {
        if !COMPRESSED_SOCKETS.contains(&request.url().split('?').next().unwrap_or("")) {
            request.edit_headers(|headers| headers.remove("sec-websocket-extensions"));
        }
    });
    let _ = app.register_websocket_with(ws::ServerOptions { per_message_deflate: true.into(), ..ws::ServerOptions::default() });

    let auth = Rc::new(AuthGate::new(options.mode, &services));
    let ctx = Rc::new(ServerContext { app: app.clone(), config, resolved, client_config, services, options, auth });
    auth_gate::register(&ctx);
    routes::config::register(&ctx);
    routes::projects::register(&ctx);
    routes::config::register_app_config(&ctx);
    routes::git_accounts::register(&ctx);
    routes::files::register(&ctx);
    routes::git::register(&ctx);
    routes::system::register(&ctx);
    routes::agent_accounts::register(&ctx);
    routes::system::register_registry_actions(&ctx);
    routes::sessions::register(&ctx);
    routes::browsers::register(&ctx);
    routes::sessions::register_io(&ctx);
    routes::library::register(&ctx);
    routes::streams::register(&ctx);
    routes::web::register(&ctx);
    app
}
