//! Port of apps/daemon/src/desktops/manager.test.ts
//!
//! The manager against a scripted tmux: the "host" writes `ready` and the "app" its `.pgid` and `.exit` as the real scripts do (write, then
//! rename into place), so the manager's own watchers drive it. No X server, no real process.
use super::*;
use orq_config_3::config_pkg::desktops_index_path;
use orq_desktops_x11_1::desktops::windows::{DesktopWindowSnapshot, DesktopWindowTrackerEvents};
use rt::Deferred;
use rt::console::silent;
use rt::testing::temp_dir;

pub(super) const HOST: DesktopHostStatus = DesktopHostStatus {
    available: true,
    audio_available: false,
    tools: Vec::new(),
    ffmpeg_pulse: false,
    ffmpeg_opus: false,
    render_node: false,
    tmux_usable: true,
    warnings: Vec::new(),
    install_hint: None,
    can_install: None,
    installs_on_open: None,
    voxl: None,
};

/// Written beside, then renamed into place.
pub(super) async fn atomic_write(path: &str, value: &str) -> Result<()> {
    let staged = format!("{path}.tmp");
    rt::fs::write_file(&staged, value).await?;
    rt::fs::rename(&staged, path).await
}

/// A window tracker without an X server.
#[derive(Default)]
pub(super) struct NoTracker(DesktopWindowTrackerEvents);
#[async_trait(?Send)]
impl WindowTracker for NoTracker {
    fn events(&self) -> &DesktopWindowTrackerEvents {
        &self.0
    }
    async fn start(&self) -> Result<()> {
        Err(Error::new("no X server in this test"))
    }
    fn stop(&self) {}
    fn snapshot(&self) -> DesktopWindowSnapshot {
        DesktopWindowSnapshot::default()
    }
    fn refresh_apps(&self) {}
    async fn action(&self, _window_id: &str, _action: DesktopWindowAction) -> Result<()> {
        Err(Error::new("no X server in this test"))
    }
}

/// A silent manager of `appdir` without an X server, on `tmux` and a host that has everything.
pub(super) fn options(appdir: &str, tmux: Rc<dyn DesktopTmux>) -> DesktopManagerOptions {
    DesktopManagerOptions {
        create_tracker: Some(Rc::new(|_| Rc::new(NoTracker::default()))),
        tmp_dir: Some(appdir.into()),
        logger: Some(silent()),
        ..DesktopManagerOptions::new(appdir, desktops_index_path(appdir), tmux, Rc::new(|| Box::pin(async { Ok(HOST) })))
    }
}

/// The next event.
pub(super) fn next<E: Clone + 'static>(events: &Emitter<E>) -> Promise<E> {
    let seen = Deferred::new();
    let next = seen.promise();
    events.once(move |event| _ = seen.resolve(event.clone()));
    next
}
/// The desktop's summary once `predicate` holds: now, or at the update that makes it so.
pub(super) fn until(manager: &DesktopManager, id: &str, predicate: impl Fn(&DesktopSummary) -> bool + 'static) -> Promise<DesktopSummary> {
    if let Some(current) = manager.get(id).filter(|current| predicate(current)) {
        return Promise::resolved(current);
    }
    let (found, id) = (Deferred::new(), id.to_owned());
    let promise = found.promise();
    manager.events.updated.on(move |summary| {
        if summary.id == id && predicate(summary) {
            found.resolve(summary.clone());
        }
    });
    promise
}
/// The app in a summary has `status`.
pub(super) fn app_is(summary: &DesktopSummary, app_id: &str, status: DesktopAppStatus) -> bool {
    summary.apps.iter().any(|app| app.id == app_id && app.status == status)
}

/// The host comes up at once on display 99; an app starts: its group recorded, nothing else yet.
struct ScriptedTmux;
#[async_trait(?Send)]
impl DesktopTmux for ScriptedTmux {
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        atomic_write(&format!("{}/ready", opts.cwd), "99\n").await
    }
    async fn new_service_window(&self, opts: NewServiceWindowOptions) -> Result<()> {
        atomic_write(&format!("{}/apps/{}.pgid", opts.args[1], opts.args[2]), "999999\n").await
    }
    async fn list_service_sessions(&self, _prefix: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn list_service_windows(&self, _session: &str) -> Result<Vec<ServiceWindow>> {
        Ok(Vec::new())
    }
    async fn kill_service_session(&self, _name: &str) -> Result<()> {
        Ok(())
    }
}

/// an app's exit is never seen as exited without its code: every summary sampled while it lands
#[rt::test]
async fn an_apps_exit_is_never_seen_without_its_code() {
    let temp = temp_dir("orq-desktop-manager-");
    let appdir = temp.path().to_owned();
    let manager = DesktopManager::new(DesktopManagerOptions {
        base_env: Some(Rc::new(|| [("PATH".to_owned(), "/usr/bin:/bin".to_owned())].into())),
        render_node: Some(Rc::new(|| false)),
        ..options(&appdir, Rc::new(ScriptedTmux))
    });
    manager.load().await;

    let input = CreateDesktopInput { project_path: appdir.clone(), project_real_path: appdir.clone(), ..Default::default() };
    let desktop = manager.create(input).await.unwrap();
    assert_eq!(desktop.status, DesktopStatus::Running);
    let dir = desktop_runtime_dir(&appdir, &desktop.id);
    assert_eq!(rt::fs::stat(&format!("{dir}/Xauthority")).await.unwrap().mode & 0o777, 0o600);
    let launch = LaunchAppInput { command: "true".into(), cwd: appdir.clone(), env: Env::new() };
    let app = manager.launch_app(&desktop.id, launch).await.unwrap();
    let sample = {
        let app_id = app.id.clone();
        move |summary: &DesktopSummary| summary.apps.iter().find(|app| app.id == app_id).map(|app| (app.status, app.exit_code))
    };
    let now = || manager.get(&desktop.id).and_then(|summary| sample(&summary));
    let is = |status: DesktopAppStatus| now().is_some_and(|(current, _)| current == status);
    // Running first: the `.pgid` the window wrote has been taken in.
    while !is(DesktopAppStatus::Running) {
        rt::promise::tick().await;
    }

    // Every update emitted while the exit lands, and `get()` once per turn until it has.
    let seen: Rc<RefCell<Vec<(DesktopAppStatus, Option<i64>)>>> = Rc::default();
    let (updates, id, sampled) = (seen.clone(), desktop.id.clone(), sample.clone());
    manager.events.updated.on(move |summary| {
        if summary.id == id {
            updates.borrow_mut().extend(sampled(summary));
        }
    });
    atomic_write(&format!("{dir}/apps/{}.exit", app.id), "3\n").await.unwrap();
    while !is(DesktopAppStatus::Exited) {
        seen.borrow_mut().extend(now());
        rt::promise::tick().await;
    }
    seen.borrow_mut().extend(now());

    let exited: Vec<_> = seen.borrow().iter().copied().filter(|(status, _)| *status == DesktopAppStatus::Exited).collect();
    assert!(!exited.is_empty());
    assert!(exited.iter().all(|(_, code)| *code == Some(3)), "exited ⇒ its exit code, in every sample: {exited:?}");
    // Watchers and index writes end before the directory goes.
    manager.shutdown().await;
}

/// the first app waits for the window manager
/// the first app waits for the window manager, but no longer than its bound
#[rt::test(paused)]
async fn the_first_app_waits_for_the_window_manager() {
    /// A display whose window manager comes when told.
    struct Unmanaged(NoTracker, Promise<()>);
    #[async_trait(?Send)]
    impl WindowTracker for Unmanaged {
        fn events(&self) -> &DesktopWindowTrackerEvents {
            self.0.events()
        }
        async fn start(&self) -> Result<()> {
            Ok(())
        }
        fn stop(&self) {}
        fn snapshot(&self) -> DesktopWindowSnapshot {
            self.0.snapshot()
        }
        fn refresh_apps(&self) {}
        async fn action(&self, window_id: &str, action: DesktopWindowAction) -> Result<()> {
            self.0.action(window_id, action).await
        }
        async fn window_manager(&self) -> Result<()> {
            self.1.clone().await;
            Ok(())
        }
    }
    for comes in [true, false] {
        let temp = temp_dir("orq-desktop-manager-");
        let (openbox, waiting) = (Deferred::new(), Deferred::new());
        let (up, asked) = (openbox.promise(), waiting.clone());
        let manager = DesktopManager::new(DesktopManagerOptions {
            create_tracker: Some(Rc::new(move |_| {
                asked.resolve(());
                Rc::new(Unmanaged(NoTracker::default(), up.clone()))
            })),
            ..options(temp.path(), Rc::new(ScriptedTmux))
        });
        manager.load().await;
        let app = LaunchAppInput { command: "true".into(), cwd: temp.path().into(), env: Env::new() };
        let creating = rt::spawn({
            let manager = manager.clone();
            async move { manager.create(CreateDesktopInput { app: Some(app), ..in_project("/ws/p") }).await }
        });
        waiting.promise().await;
        rt::time::sleep(WINDOW_MANAGER_TIMEOUT_MS - 1).await;
        assert!(manager.list(None, None)[0].apps.is_empty(), "nothing opens a window yet");
        if comes {
            openbox.resolve(());
        }
        assert_eq!(creating.await.unwrap().apps.len(), 1);
        manager.shutdown().await;
    }
}

fn in_project(project: &str) -> CreateDesktopInput {
    CreateDesktopInput { project_path: project.into(), project_real_path: project.into(), ..Default::default() }
}

/// a desktop whose directory cannot be removed still stops, restarts and closes
#[rt::test]
async fn a_directory_that_cannot_be_removed_holds_nothing_up() {
    #[derive(Default)]
    struct Warnings(RefCell<Vec<String>>);
    impl Logger for Warnings {
        fn warn(&self, line: &str) {
            self.0.borrow_mut().push(line.into());
        }
    }
    if rt::process::getuid() == 0 {
        eprintln!("skipped: root removes anything");
        return;
    }
    let temp = temp_dir("orq-desktop-manager-");
    let logger = Rc::new(Warnings::default());
    let manager = DesktopManager::new(DesktopManagerOptions { logger: Some(logger.clone()), ..options(temp.path(), Rc::new(ScriptedTmux)) });
    manager.load().await;
    let id = manager.create(in_project("/ws/p")).await.unwrap().id;
    // As what a program run with sudo leaves: a directory this user cannot empty.
    let foreign = format!("{}/run/foreign", desktop_runtime_dir(temp.path(), &id));
    rt::fs::mkdir(&foreign, rt::fs::MkdirOptions::default()).await.unwrap();
    rt::fs::write_file(&format!("{foreign}/file"), "").await.unwrap();
    rt::fs::chmod(&foreign, 0o500).await.unwrap();

    let stopped = manager.stop(&id).await;
    let restarted = manager.restart(&id).await;
    let closed = manager.close(&id).await;
    rt::fs::chmod(&foreign, 0o700).await.unwrap();
    assert_eq!(stopped.unwrap().status, DesktopStatus::Stopped);
    assert!(logger.0.borrow().iter().any(|line| line.contains("its directory could not be removed")));
    assert_eq!(restarted.unwrap().status, DesktopStatus::Running);
    closed.unwrap();
    assert!(manager.list(None, None).is_empty());
    manager.shutdown().await;
}

/// Not in the TS suite: there the queued write itself keeps the manager alive.
#[rt::test]
async fn an_index_write_still_queued_when_the_manager_goes_writes_the_records() {
    let temp = temp_dir("orq-desktop-manager-");
    let manager = DesktopManager::new(options(temp.path(), Rc::new(ScriptedTmux)));
    manager.load().await;
    let id = manager.create(in_project("/ws/p")).await.unwrap().id;
    manager.flush().await;
    // The second one waits for the first one's file.
    manager.persist();
    manager.persist();
    let written = manager.flush();
    drop(manager);
    written.await;
    let index = rt::json::parse(&rt::fs::read_file_to_string(&desktops_index_path(temp.path())).await.unwrap()).unwrap();
    assert_eq!(index["desktops"][0]["id"], id);
}

/// Not in the TS suite: a promise nobody awaits any more still runs to its end.
#[rt::test]
async fn a_project_close_whose_caller_went_away_closes_every_desktop() {
    let temp = temp_dir("orq-desktop-manager-");
    let manager = DesktopManager::new(options(temp.path(), Rc::new(ScriptedTmux)));
    manager.load().await;
    for project in ["/ws/p", "/ws/p/sub", "/ws/other"] {
        manager.create(in_project(project)).await.unwrap();
    }
    let (closed, both) = (Cell::new(0), Deferred::new());
    let gone = both.promise();
    manager.events.closed.on(move |_| {
        closed.set(closed.get() + 1);
        if closed.get() == 2 {
            both.resolve(());
        }
    });
    let mut closing = Box::pin(manager.close_for_project("/ws/p"));
    assert!(futures::poll!(closing.as_mut()).is_pending());
    drop(closing);
    assert!(rt::time::timeout(5_000, gone).await.is_some(), "both desktops of the project are closed");
    assert_eq!(manager.list(None, None).iter().map(|desktop| desktop.project_path.as_str()).collect::<Vec<_>>(), ["/ws/other"]);
    manager.shutdown().await;
}
