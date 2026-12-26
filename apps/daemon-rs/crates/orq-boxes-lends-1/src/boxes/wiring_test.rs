//! `boxes/wiring.ts` has no test file of its own: this drives a daemon's boxes through the calls `index.ts` makes, with the plugin off and on.
use super::*;
use fastify::Inject;
use orq_agent_chat_3::agent_chat::session_router::ChatSessionLifecycle;
use orq_agent_chat_5::agent_chat::service::AgentChatServiceOptions;
use orq_agent_chat_4::agent_chat::summary::SummaryPush;
use orq_agent_profile_1::agent_profile::convert::{ProfileConverterOptions, create_profile_converter};
use orq_agent_profile_2::agent_profile::service::{AgentInstallInfo, AgentProfileServiceOptions};
use orq_api_5::api_pkg::SetPluginEnabledRequest;
use orq_boxes_temporary_1::boxes::temporary::tools::TemporaryBoxToolsDeps;
use orq_config_3::config_pkg::box_agent_builds_dir;
use orq_html_preview_1::plugins::plugins_service::PluginsServiceOptions;
use orq_root_2::browsers::BrowserManagerOptions;
use orq_root_4::agent_accounts::AgentAccountsOptions;
use orq_root_6::accounts::AccountsServiceOptions;
use orq_root_6::sessions::{LocalSessionManager, RenameSessionOptions, SessionManagerOptions};
use rt::fs::{self, MkdirOptions};
use rt::testing::{TempDir, temp_dir};
use rt::{json, path};
use serde_json::json;
use std::cell::Cell;

struct Unheard;
impl EventPublisher for Unheard {
    fn publish(&self, _: &str, _: &str, _: Value) {}
}
#[async_trait(?Send)]
impl SummaryPush for Unheard {
    async fn notify_structural(&self, _: &SessionSummary, _: orq_agent_chat_2::agent_chat::activity_ladder::ChatPushType) {}
}
#[async_trait(?Send)]
impl ChatSessionLifecycle for Unheard {
    async fn create(&self, _: CreateSessionRequest) -> Result<SessionSummary> {
        Err(Error::new("no chat is opened here"))
    }
    fn on_close(&self, _: &str) {}
    fn on_rename(&self, _: &str, _: &str, _: RenameSessionOptions) {}
}

/// Every warning and error the daemon would print.
#[derive(Default)]
struct Complaints(RefCell<Vec<String>>);
impl Logger for Complaints {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}

struct Daemon {
    root: TempDir,
    boxes: Rc<DaemonBoxes>,
    plugins: Rc<PluginsService>,
    catalog: Rc<RegistryService>,
    complaints: Rc<Complaints>,
}
impl Daemon {
    async fn new() -> Self {
        let root = temp_dir("orq-boxes-wiring-");
        let base_dir = root.join("appdir");
        let daemon_dir = path::join(&[&base_dir, "daemon"]);
        // orq-agent is there already: turning the plugin on builds nothing.
        let builds = box_agent_builds_dir(&base_dir);
        for dir in [&daemon_dir, &builds, &root.join("home"), &root.join("workspaces")] {
            fs::mkdir(dir, MkdirOptions::RECURSIVE).await.unwrap();
        }
        fs::write_file(&path::join(&[&builds, "manifest.json"]), r#"{"version":"1.0.0","platforms":{}}"#).await.unwrap();

        let complaints = Rc::new(Complaints::default());
        let workspaces = root.join("workspaces");
        let workspaces_dir: Rc<dyn Fn() -> String> = Rc::new(move || workspaces.clone());
        let write_json: Rc<dyn Fn(String, Value) -> LocalBoxFuture<'static, Result<()>>> = Rc::new(|file, value| {
            Box::pin(async move {
                fs::mkdir(&path::dirname(&file), MkdirOptions::RECURSIVE).await?;
                fs::write_file(&file, json::stringify(&value)).await
            })
        });
        let plugins = PluginsService::new(PluginsServiceOptions {
            env: Some(Env::default()),
            write_preload: Some(Rc::new(|_, _| Box::pin(async { Ok(()) }))),
            set_session_preload: Some(Rc::new(|_| {})),
            logger: Some(rt::console::silent()),
            ..PluginsServiceOptions::new(base_dir.as_str(), workspaces_dir.clone(), write_json.clone())
        })
        .unwrap();
        plugins.start().await;
        let catalog = RegistryService::new(daemon_dir.as_str());
        let accounts_file = path::join(&[&daemon_dir, "accounts.json"]);
        let keys_dir = path::join(&[&daemon_dir, "keys"]);
        let offline = LocalTailscaleDeps {
            run: Some(Rc::new(|_, _, _| Box::pin(async { Err(Error::new("spawn tailscale ENOENT")) }))),
            ..LocalTailscaleDeps::new(Rc::new(|| DaemonHttpAddress { host: "127.0.0.1".into(), port: 1 }))
        };
        let boxes = create_daemon_boxes(DaemonBoxesDeps {
            base_dir: base_dir.clone(),
            keys_dir: keys_dir.clone(),
            home: root.join("home"),
            env: Env::default(),
            daemon_http: offline.daemon_http.clone(),
            accounts: AccountsService::new(
                accounts_file.as_str(),
                keys_dir,
                AccountsServiceOptions { exec: None, refresh_known_hosts: Some(false) },
            ),
            agent_accounts: AgentAccountsService::new(AgentAccountsOptions {
                index_file: path::join(&[&daemon_dir, "agent-accounts.json"]),
                accounts_dir: agent_accounts_dir(&base_dir),
                userhome: root.join("home"),
                now: Rc::new(rt::time::now_ms),
                logger: Some(rt::console::silent()),
            }),
            plugins: plugins.clone(),
            broadcaster: Rc::new(Unheard),
            catalog: catalog.clone(),
            workspaces_dir,
            accounts_file,
            workspaces_meta_file: path::join(&[&daemon_dir, "workspaces.json"]),
            write_json,
            session_path: Rc::new(|| "/usr/bin".into()),
            logger: complaints.clone(),
            gui_installer: None,
            voxl_status: None,
            ssh_config_include: None,
            local_tailscale: Some(create_local_tailscale(offline)),
        });
        Self { root, boxes, plugins, catalog, complaints }
    }

    fn agent_chat(&self) -> Rc<AgentChatService> {
        let base_dir = self.root.join("appdir");
        AgentChatService::new(AgentChatServiceOptions {
            daemon_dir: path::join(&[&base_dir, "daemon"]),
            cwd: base_dir.clone(),
            base_dir,
            now: None,
            daemon_socket_path: None,
            platform: "linux".into(),
            session_path: "/usr/bin".into(),
            env: Env::default(),
            tmux: None,
            broadcaster: Rc::new(Unheard),
            push: Rc::new(Unheard),
            registry_entry: Rc::new(|_| None),
            resolve_launch_env: Rc::new(|_, _| Box::pin(async { Ok(None) })),
            system_claude_config_file: Rc::new(|| "/nonexistent/.claude.json".into()),
            resolve_trusted_project_dir: Rc::new(|_| Box::pin(async { Ok(None) })),
            local_images: None,
            send_attachment: Rc::new(|_, _| Box::pin(async { Err(Error::new("no attachment is sent here")) })),
            html_preview: None,
            list_managed_accounts: None,
            session_profiles: None,
            boxes: None,
            git_status_short: None,
            logger: None,
        })
    }

    /// `start` and `attach`, as `start_daemon` calls them. The answer: the temporary-box tools the chats get.
    async fn attached(&self) -> Rc<TemporaryBoxTools> {
        self.boxes.start().await;
        let agent_chat = self.agent_chat();
        let catalog = self.catalog.clone();
        let host = move |index: Rc<dyn SessionIndexContributor>| -> Rc<dyn ISessionManager> {
            LocalSessionManager::new(catalog, SessionManagerOptions { index_contributor: Some(index), ..Default::default() }, None)
        };
        let pty = self.boxes.wrap_sessions(host, compose_index_contributors(vec![]));
        let tools = TemporaryBoxTools::new(TemporaryBoxToolsDeps { is_chat_open: None, clock: None, new_id: None, logger: None });
        let attachment = DaemonBoxesAttachment {
            sessions: ChatAwareSessionManager::new(pty, agent_chat.chat.clone(), Rc::new(Unheard)),
            browsers: BrowserManager::new(BrowserManagerOptions {
                index_file: self.root.join("browsers.json"),
                profiles_dir: self.root.join("browser-profiles"),
                resolve_chromium: Rc::new(|| None),
                remote_chrome: None,
            }),
            agent_chat,
            agent_profile: AgentProfileService::new(AgentProfileServiceOptions {
                logger: Some(rt::console::silent()),
                ..AgentProfileServiceOptions::new(
                    IndexMap::new(),
                    Rc::new(|_| AgentInstallInfo::default()),
                    create_profile_converter(ProfileConverterOptions { temp_root: self.root.join("never-used") }),
                )
            }),
            temporary_box_tools: tools.clone(),
            sessions_loaded: Rc::new(|| true),
        };
        self.boxes.attach(attachment).await.unwrap();
        tools
    }

    async fn switch(&self, enabled: bool) {
        let settled = rt::Deferred::new();
        let seen = settled.clone();
        let changed = self.plugins.events.on(move |response| {
            if response.plugins.iter().any(|plugin| plugin.id == PluginId::EphemeralVms && plugin.enabled == enabled) {
                _ = seen.resolve(());
            }
        });
        self.plugins.update(PluginId::EphemeralVms, SetPluginEnabledRequest { enabled: Some(enabled), engine: None }).await.unwrap();
        settled.promise().await;
        changed.off();
    }

    async fn status(&self, mode: DaemonBoxesRouteMode, url: &str) -> i64 {
        let app = Fastify::default();
        app.register_websocket().await.unwrap();
        self.boxes.register_routes(&app, mode);
        let request = if url == orq_api_5::api_pkg::box_routes::INTERNAL_TOKEN { Inject::post(url) } else { Inject::get(url) };
        app.inject(request).await.unwrap().status_code
    }
}

/// The box tools are advertised while the plugin is on, and gone again when it is off or the daemon stops.
#[rt::test]
async fn the_box_tools_follow_the_plugin_from_attach_to_stop() {
    let daemon = Daemon::new().await;
    let tools = daemon.attached().await;
    assert!(!tools.available(), "the plugin is off");
    let changes = Rc::new(Cell::new(0));
    let counted = changes.clone();
    let _listening = tools.on_availability_change(move || counted.set(counted.get() + 1));

    daemon.switch(true).await;
    assert!(tools.available());
    daemon.switch(false).await;
    assert!(!tools.available());
    daemon.switch(true).await;
    assert!(tools.available());
    assert_eq!(changes.get(), 3);

    daemon.boxes.stop().await;
    assert!(!tools.available());
    assert_eq!(*daemon.complaints.0.borrow(), Vec::<String>::new());
}

/// A host project keeps its own suggestions and has no forwarded port.
#[rt::test]
async fn a_host_project_is_left_alone() {
    let daemon = Daemon::new().await;
    let project = daemon.root.join("workspaces/acme/app");
    let sniffed = vec!["http://localhost:5173".to_owned()];
    assert_eq!(daemon.boxes.browser_suggestions(&project, sniffed.clone()).await, sniffed, "before attach");
    daemon.attached().await;
    assert_eq!(daemon.boxes.browser_suggestions(&project, sniffed.clone()).await, sniffed);
    assert_eq!(daemon.boxes.preview_host_port(&project, 5173).await.unwrap(), None);
    daemon.boxes.stop().await;
}

/// The agent host's token route is the socket's alone; the lends list is on both transports, and answers 503 before `attach`.
#[rt::test]
async fn the_agent_hosts_routes_are_on_the_socket_only() {
    use orq_api_5::api_pkg::{account_lend_routes, box_routes};
    use DaemonBoxesRouteMode::{Local, Remote};
    let daemon = Daemon::new().await;
    assert_eq!(daemon.status(Local, account_lend_routes::ALL).await, 503);
    daemon.attached().await;
    for mode in [Local, Remote] {
        assert_eq!(daemon.status(mode, account_lend_routes::ALL).await, 200);
    }
    assert_ne!(daemon.status(Local, box_routes::INTERNAL_TOKEN).await, 404);
    assert_eq!(daemon.status(Remote, box_routes::INTERNAL_TOKEN).await, 404);
    daemon.boxes.stop().await;
}
