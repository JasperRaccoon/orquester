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
