//! Port of apps/daemon/src/desktops/desktop-manager.integration.test.ts
//!
//! Desktop spec §13.4 steps 1–5 and 7, for real: Xvnc, Openbox and xterm in a temp appdir on a throwaway `tmux -S` server, never the daemon's.
//! Every wait is an event (manager events, the manager's own watches) with a timeout. Each step makes the desktop it needs, instead of
//! carrying on with the one of the step before.
use super::*;
use crate::desktops::host_status::{DesktopHostProbe, DesktopHostProbeOptions, resolve_tool};
use orq_config_3::config_pkg::{desktops_index_path, desktops_runtime_dir};
use orq_html_preview_1::plugins::session_env::set_session_node_preload;
use orq_root_5::tmux::{tmux_available, tmux_version_ok};
use rt::Deferred;
use rt::fs::{self, MkdirOptions, sync};
use rt::process::{SpawnSyncOptions, exec_file_sync, kill};
use rt::testing::{TempDir, temp_dir};
use rt::time::timeout;
use std::collections::HashSet;

const SECRET: &str = "s3cr3t-launch-value";
const EXIT_COMMAND: &str = "sh -c 'exit 3'";
const UPDATE_TIMEOUT_MS: i64 = 15_000;

/// Why this host cannot run these, or `None`.
fn skip_reason() -> Option<String> {
    let missing: Vec<&str> = ["Xvnc", "openbox", "dbus-daemon", "tmux", "xterm"].into_iter().filter(|tool| resolve_tool(tool, None).is_none()).collect();
    if !missing.is_empty() {
        return Some(format!("missing {}", missing.join(", ")));
    }
    (!tmux_available() || !tmux_version_ok()).then(|| "tmux ≥ 3.2 unavailable".into())
}

/// The real tmux, every call's arguments recorded.
struct RecordingTmux {
    tmux: Tmux,
    calls: Rc<RefCell<Vec<String>>>,
}
#[async_trait(?Send)]
impl DesktopTmux for RecordingTmux {
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        self.calls.borrow_mut().push(format!("{opts:?}"));
        self.tmux.new_service_session(opts).await
    }
    async fn new_service_window(&self, opts: NewServiceWindowOptions) -> Result<()> {
        self.calls.borrow_mut().push(format!("{opts:?}"));
        self.tmux.new_service_window(opts).await
    }
    async fn list_service_sessions(&self, prefix: &str) -> Result<Vec<String>> {
        self.calls.borrow_mut().push(prefix.into());
        self.tmux.list_service_sessions(prefix).await
    }
    async fn list_service_windows(&self, session: &str) -> Result<Vec<ServiceWindow>> {
        self.calls.borrow_mut().push(session.into());
        self.tmux.list_service_windows(session).await
    }
    async fn kill_service_session(&self, name: &str) -> Result<()> {
        self.calls.borrow_mut().push(name.into());
        self.tmux.kill_service_session(name).await;
        Ok(())
    }
}

struct ErrorsOnly;
impl Logger for ErrorsOnly {
    fn error(&self, line: &str) {
        eprintln!("{line}");
    }
}

/// Resolves with the first event matching `predicate`; panics after `timeout_ms`.
async fn next_event<E: Clone + 'static>(events: &Emitter<E>, predicate: impl Fn(&E) -> bool + 'static, timeout_ms: i64) -> E {
    let found = Deferred::new();
    let promise = found.promise();
    let listener = events.on(move |event| {
        if predicate(event) {
            found.resolve(event.clone());
        }
    });
    let event = timeout(timeout_ms, promise).await.expect("timed out waiting for the event");
    listener.off();
    event
}

/// An appdir with its own tmux server; dropping it takes down whatever is left.
struct Host {
    _temp: TempDir,
    appdir: String,
    project: String,
    tmux_socket: String,
    manager: Rc<DesktopManager>,
    /// Every tmux call's arguments, to prove no command line or env value reaches an argv.
    tmux_calls: Rc<RefCell<Vec<String>>>,
    /// Process groups the desktop ever had (host + apps), checked after stop and killed at the end.
    groups: RefCell<HashSet<i64>>,
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = exec_file_sync("tmux", &["-S", &self.tmux_socket, "kill-server"], SpawnSyncOptions::default());
        // Belt and braces: nothing of the desktop may outlive the test run.
        for pgid in self.groups.borrow().iter().filter(|pgid| **pgid > 1) {
            let _ = kill(-pgid, SIGKILL);
        }
    }
}
impl Host {
    /// `None`, saying why, where the tools are missing.
    async fn new() -> Option<Self> {
        if let Some(reason) = skip_reason() {
            eprintln!("skipped: {reason}");
            return None;
        }
        let temp = temp_dir("orq-desktop-it-");
        let appdir = sync::realpath(temp.path()).unwrap();
        let (tmux_socket, project) = (format!("{appdir}/tmux.sock"), format!("{appdir}/ws/proj"));
        sync::mkdir(&project, MkdirOptions::RECURSIVE).unwrap();
        sync::mkdir(&desktops_runtime_dir(&appdir), MkdirOptions::RECURSIVE.mode(0o700)).unwrap();
        let tmux_calls = Rc::default();
        let manager = make_manager(&appdir, &tmux_socket, &tmux_calls);
        let host = Self { _temp: temp, appdir, project, tmux_socket, manager, tmux_calls, groups: RefCell::default() };
        host.manager.load().await;
        host.manager.reattach().await.unwrap();
        Some(host)
    }
    /// A running desktop, its host's group noted.
    async fn create(&self) -> DesktopSummary {
        let created = self.manager.create(CreateDesktopInput {
            project_path: self.project.clone(),
            project_real_path: self.project.clone(),
            title: Some("IT".into()),
            size: Some(RequestedDesktopSize { width: 1024.0, height: 768.0 }),
            ..Default::default()
        });
        let created = created.await.unwrap();
        assert_eq!(created.status, DesktopStatus::Running, "{:?}", created.error);
        self.note_host_group(&created.id).await;
        created
    }
    async fn note_host_group(&self, id: &str) -> i64 {
        let windows = Tmux::new(&self.tmux_socket).list_service_windows(&desktop_session_name(id)).await.unwrap();
        let pane_pid = windows.iter().find(|window| window.name == "host").expect("host window").pane_pid;
        self.groups.borrow_mut().insert(pane_pid);
        pane_pid
    }
    fn dir(&self, id: &str) -> String {
        desktop_runtime_dir(&self.appdir, id)
    }
    async fn launch(&self, id: &str, command: &str, env: &[(&str, &str)]) -> String {
        let env = env.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect();
        self.manager.launch_app(id, LaunchAppInput { command: command.into(), cwd: self.project.clone(), env }).await.unwrap().id
    }
    /// Launch, wait until it runs, and note its group.
    async fn launch_running(&self, id: &str, command: &str) -> String {
        let app_id = self.launch(id, command, &[]).await;
        self.until_app(id, &app_id, DesktopAppStatus::Running).await;
        let pgid = fs::read_file_to_string(&format!("{}/apps/{app_id}.pgid", self.dir(id))).await.unwrap();
        self.groups.borrow_mut().insert(pgid.trim().parse().unwrap());
        app_id
    }
    /// Wait until the desktop's summary satisfies `predicate` (checked now, then on every update).
    async fn until(&self, id: &str, predicate: impl Fn(&DesktopSummary) -> bool + 'static) -> DesktopSummary {
        if let Some(current) = self.manager.get(id).filter(|current| predicate(current)) {
            return current;
        }
        let id = id.to_owned();
        next_event(&self.manager.events.updated, move |summary| summary.id == id && predicate(summary), UPDATE_TIMEOUT_MS).await
    }
    async fn until_app(&self, id: &str, app_id: &str, status: DesktopAppStatus) -> DesktopSummary {
        let app_id = app_id.to_owned();
        self.until(id, move |summary| summary.apps.iter().any(|app| app.id == app_id && app.status == status)).await
    }
    /// xterm, its window seen, then closed: the app exits.
    async fn open_and_close_xterm(&self, id: &str) -> (String, DesktopWindow, DesktopSummary) {
        let app_id = self.launch_running(id, "xterm -e cat").await;
        let owner = app_id.clone();
        let window_of = move |windows: &[DesktopWindow]| windows.iter().find(|window| window.app_id.as_ref() == Some(&owner)).cloned();
        let window = match window_of(&self.manager.get(id).unwrap().windows) {
            Some(window) => window,
            None => {
                let (wanted, find) = (id.to_owned(), window_of.clone());
                let opened = move |payload: &DesktopWindowsPayload| payload.desktop_id == wanted && find(&payload.windows).is_some();
                window_of(&next_event(&self.manager.events.windows, opened, 10_000).await.windows).unwrap()
            }
        };
        self.manager.window_action(id, &window.id, DesktopWindowAction::Close).await.unwrap();
        let after = self.until_app(id, &app_id, DesktopAppStatus::Exited).await;
        (app_id, window, after)
    }
    fn live_members(&self) -> Vec<String> {
        live_members(&self.groups.borrow())
    }
}

fn make_manager(appdir: &str, tmux_socket: &str, calls: &Rc<RefCell<Vec<String>>>) -> Rc<DesktopManager> {
    let probe = DesktopHostProbe::new(DesktopHostProbeOptions::default());
    let tmux = Rc::new(RecordingTmux { tmux: Tmux::new(tmux_socket), calls: calls.clone() });
    let host_status: HostStatusFn = Rc::new(move || {
        let probe = probe.clone();
        Box::pin(async move { probe.status().await })
    });
    DesktopManager::new(DesktopManagerOptions {
        logger: Some(Rc::new(ErrorsOnly)),
        ..DesktopManagerOptions::new(appdir, desktops_index_path(appdir), tmux, host_status)
    })
}

/// Live (non-zombie) processes whose process group is in `pgids`, from /proc.
fn live_members(pgids: &HashSet<i64>) -> Vec<String> {
    let mut found = Vec::new();
    for entry in sync::readdir("/proc").unwrap() {
        if !entry.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let Ok(stat) = sync::read_file_to_string(&format!("/proc/{entry}/stat")) else { continue };
        let close = stat.rfind(')').unwrap();
        let mut fields = stat[close + 2..].split(' ');
        let (state, pgrp) = (fields.next().unwrap(), fields.nth(1).unwrap());
        if pgids.contains(&pgrp.parse().unwrap()) && state != "Z" {
            found.push(format!("{entry} {} {state}", &stat[..=close]));
        }
    }
    found
}
fn all_exited(summary: &DesktopSummary) -> bool {
    summary.apps.iter().all(|app| app.status == DesktopAppStatus::Exited)
}

/// 1. create a desktop; it becomes running
#[rt::test]
async fn a_created_desktop_becomes_running() {
    let Some(host) = Host::new().await else { return };
    let created = host.create().await;
    assert!(created.display.is_some());
    assert_eq!(created.size, DesktopSize { width: 1024, height: 768 });
    let dir = host.dir(&created.id);
    assert!(sync::exists(&format!("{dir}/vnc.sock")));
    assert!(sync::exists(&format!("{dir}/Xauthority")));
    assert_eq!(host.manager.vnc_socket_path(&created.id), Some(format!("{dir}/vnc.sock")));
    host.manager.shutdown().await;
}

/// Not in TS: the first app of a new desktop, which the manager launches as soon as the host is up, has its window managed.
#[rt::test]
async fn the_first_apps_window_is_managed() {
    let Some(host) = Host::new().await else { return };
    let managed = Deferred::new();
    let seen = managed.promise();
    host.manager.events.windows.on(move |payload| {
        if payload.windows.iter().any(|window| window.app_id.is_some()) {
            managed.resolve(());
        }
    });
    let app = LaunchAppInput { command: "xterm -e cat".into(), cwd: host.project.clone(), env: Env::new() };
    let input = CreateDesktopInput { project_path: host.project.clone(), project_real_path: host.project.clone(), app: Some(app), ..Default::default() };
    let desktop = host.manager.create(input).await.unwrap();
    host.note_host_group(&desktop.id).await;
    timeout(10_000, seen).await.expect("the window is in the window manager's list");
    host.manager.close(&desktop.id).await.unwrap();
    host.manager.shutdown().await;
}

/// 2–3. xterm's window appears with its appId; closing it exits the app, not the desktop
#[rt::test]
async fn closing_an_apps_window_exits_the_app_not_the_desktop() {
    let Some(host) = Host::new().await else { return };
    let id = host.create().await.id;
    let (_, window, after) = host.open_and_close_xterm(&id).await;
    assert!(window.wm_class.as_ref().is_some_and(|class| class.to_lowercase().contains("xterm")), "{:?}", window.wm_class);
    assert_eq!(after.status, DesktopStatus::Running);
    host.manager.shutdown().await;
}

/// 4. an app exiting with 3 is exited with code 3; no argv ever held a command or env value
#[rt::test]
async fn an_apps_exit_code_is_kept_and_no_argv_holds_its_command() {
    let Some(host) = Host::new().await else { return };
    let id = host.create().await.id;
    let app_id = host.launch(&id, EXIT_COMMAND, &[("ORQ_IT_SECRET", SECRET)]).await;
    let summary = host.until_app(&id, &app_id, DesktopAppStatus::Exited).await;
    assert_eq!(summary.apps.iter().find(|app| app.id == app_id).unwrap().exit_code, Some(3));
    assert_eq!(summary.status, DesktopStatus::Running);
    let app_file = |ext: &str| format!("{}/apps/{app_id}.{ext}", host.dir(&id));
    assert!(!fs::read_file_to_string(&app_file("pgid")).await.unwrap().is_empty());
    // The env file is consumed by app-run.sh.
    assert!(!sync::exists(&app_file("env")));
    assert!(!host.tmux_calls.borrow().is_empty());
    for call in host.tmux_calls.borrow().iter() {
        assert!(!call.contains(SECRET), "{call}");
        assert!(!call.contains("exit 3"), "{call}");
    }
    host.manager.shutdown().await;
}

/// 4b. an app gets the plugins' NODE_OPTIONS preload after its own NODE_OPTIONS, only while one is active
#[rt::test]
async fn an_app_gets_the_plugins_node_options_preload() {
    let Some(host) = Host::new().await else { return };
    let id = host.create().await.id;
    let launches = Cell::new(0);
    let node_options_of = async |env: &[(&str, &str)]| {
        launches.set(launches.get() + 1);
        let out = format!("{}/node-options-{}", host.appdir, launches.get());
        let app_id = host.launch(&id, &format!("printf '%s' \"${{NODE_OPTIONS-<unset>}}\" > '{out}'"), env).await;
        host.until_app(&id, &app_id, DesktopAppStatus::Exited).await;
        fs::read_file_to_string(&out).await.unwrap()
    };
    // The base env is this process's (the daemon's), whatever NODE_OPTIONS it has.
    let daemon_options = rt::env::get("NODE_OPTIONS");
    assert_eq!(node_options_of(&[]).await, daemon_options.as_deref().unwrap_or("<unset>"));
    let preload = format!("{}/preload.cjs", host.appdir);
    set_session_node_preload(Some(&preload));
    let require_option = format!("--require \"{preload}\"");
    let expected = match daemon_options.as_deref().map(str::trim).filter(|options| !options.is_empty()) {
        Some(options) => format!("{options} {require_option}"),
        None => require_option.clone(),
    };
    assert_eq!(node_options_of(&[]).await, expected);
    assert_eq!(node_options_of(&[("NODE_OPTIONS", "--no-warnings")]).await, format!("--no-warnings {require_option}"));
    set_session_node_preload(None);
    host.manager.shutdown().await;
}

/// 5. a second manager over the same appdir reattaches the running desktop and its apps
#[rt::test]
async fn a_second_manager_reattaches_the_running_desktop() {
    let Some(host) = Host::new().await else { return };
    let id = host.create().await.id;
    let (xterm, ..) = host.open_and_close_xterm(&id).await;
    let exit = host.launch(&id, EXIT_COMMAND, &[]).await;
    host.until_app(&id, &exit, DesktopAppStatus::Exited).await;
    host.manager.flush().await;
    let restarted = make_manager(&host.appdir, &host.tmux_socket, &host.tmux_calls);
    restarted.load().await;
    assert_eq!(restarted.get(&id).unwrap().status, DesktopStatus::Stopped, "status is never trusted from disk");
    restarted.reattach().await.unwrap();
    let summary = restarted.get(&id).unwrap();
    assert_eq!(summary.status, DesktopStatus::Running);
    assert_eq!(summary.display, host.manager.get(&id).unwrap().display);
    let app = |app_id: &str| summary.apps.iter().find(|app| app.id == app_id).map(|app| (app.status, app.exit_code)).unwrap();
    assert_eq!(app(&exit), (DesktopAppStatus::Exited, Some(3)));
    assert_eq!(app(&xterm).0, DesktopAppStatus::Exited);
    assert_eq!(restarted.vnc_socket_path(&id), host.manager.vnc_socket_path(&id));
    restarted.shutdown().await;
    host.manager.shutdown().await;
}

/// 7. stopping the desktop leaves no process of its groups behind
#[rt::test]
async fn stopping_leaves_no_process_behind() {
    let Some(host) = Host::new().await else { return };
    let id = host.create().await.id;
    // A live app, so stop has an app group to take down too.
    host.launch_running(&id, "sleep 600").await;
    assert!(!host.live_members().is_empty(), "the desktop's processes are running before stop");

    let stopped = host.manager.stop(&id).await.unwrap();
    assert_eq!(stopped.status, DesktopStatus::Stopped);
    assert_eq!(stopped.display, None);
    assert!(all_exited(&stopped));
    assert_eq!(host.manager.vnc_socket_path(&id), None);
    assert!(!sync::exists(&host.dir(&id)));
    assert_eq!(Tmux::new(&host.tmux_socket).list_service_sessions("orqsvc-desktop-").await.unwrap(), Vec::<String>::new());
    assert_eq!(host.live_members(), Vec::<String>::new());
    host.manager.shutdown().await;
}

/// restart, a host crash (Xvnc killed) and close
#[rt::test]
async fn restart_a_host_crash_and_close() {
    let Some(host) = Host::new().await else { return };
    let id = host.create().await.id;
    host.manager.stop(&id).await.unwrap();
    let restarted = host.manager.restart(&id).await.unwrap();
    assert_eq!(restarted.status, DesktopStatus::Running, "{:?}", restarted.error);
    let host_group = host.note_host_group(&id).await;
    host.launch_running(&id, "sleep 600").await;

    // Kill the X server: the host script exits, its trap records host.exit, the manager marks the desktop stopped and SIGKILLs the app groups
    // the trap cannot reach.
    let members = live_members(&[host_group].into());
    let xvnc = members.iter().find(|line| line.contains("(Xvnc)")).expect("Xvnc runs in the host's group");
    kill(xvnc.split(' ').next().unwrap().parse().unwrap(), SIGKILL).unwrap();
    let crashed = host.until(&id, |summary| summary.status == DesktopStatus::Stopped).await;
    assert!(crashed.error.as_ref().is_some_and(|error| error.contains("host exited")), "{:?}", crashed.error);
    assert!(all_exited(&crashed));

    let again = host.manager.restart(&id).await.unwrap();
    assert_eq!(again.status, DesktopStatus::Running, "{:?}", again.error);
    host.note_host_group(&id).await;
    let closed: Rc<RefCell<Vec<String>>> = Rc::default();
    let ids = closed.clone();
    host.manager.events.closed.on(move |payload| ids.borrow_mut().push(payload.id.clone()));
    host.manager.close_for_project(&format!("{}/ws", host.appdir)).await;
    assert_eq!(*closed.borrow(), std::slice::from_ref(&id));
    assert!(host.manager.get(&id).is_none());
    assert!(!sync::exists(&host.dir(&id)));
    host.manager.flush().await;
    let index = json::parse(&fs::read_file_to_string(&desktops_index_path(&host.appdir)).await.unwrap()).unwrap();
    assert_eq!(index["desktops"], json!([]));
    assert_eq!(host.live_members(), Vec::<String>::new());
    host.manager.shutdown().await;
}
