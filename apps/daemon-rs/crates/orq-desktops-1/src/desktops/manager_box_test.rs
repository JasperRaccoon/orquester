//! Port of apps/daemon/src/desktops/manager.box.test.ts
//!
//! The manager's VM-desktop paths against a fake box: its "machine" is a temp dir on this one (`LocalDesktopHost` underneath, a box id and a
//! link that can drop on top) and a scripted tmux whose host writes `ready` at once, as manager_test.rs does. The real stack through a box
//! link: boxes/remote/desktop's vm-desktop integration test.
use super::manager_test::{HOST as READY, app_is, atomic_write, next, options, until};
use super::*;
use crate::desktops::desktop_host::{
    DesktopAppEnvOptions, DesktopScripts, DesktopVoxlOptions, DesktopWatch, DesktopWatchChange, DesktopWatchError, LocalDesktopHostOptions,
};
use orq_api_5::api_pkg::DesktopVoxlStatus;
use orq_config_3::config_pkg::desktops_index_path;
use rt::Deferred;
use rt::process::Signal;
use rt::stream::Duplex;
use rt::testing::{TempDir, temp_dir};

fn missing() -> DesktopHostStatus {
    DesktopHostStatus { available: false, install_hint: Some("Orquester installs it when a desktop opens.".into()), ..READY }
}

/// This machine's tmux: its hosts come up at once.
struct LocalTmux;
#[async_trait(?Send)]
impl DesktopTmux for LocalTmux {
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        atomic_write(&format!("{}/ready", opts.cwd), "42\n").await
    }
    async fn new_service_window(&self, _opts: NewServiceWindowOptions) -> Result<()> {
        Ok(())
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

#[derive(Clone, Debug)]
struct Signalled {
    pgid: i64,
    signal: Signal,
    owner: Option<DesktopGroupOwner>,
}
type Ensure = Rc<dyn Fn(Rc<dyn Fn(&str)>, AbortSignal) -> LocalBoxFuture<'static, Result<DesktopHostStatus>>>;

struct FakeBox {
    this: Weak<FakeBox>,
    /// The box's `~/.orquester/desktops`.
    desktops_dir: String,
    local: Rc<LocalDesktopHost>,
    up: Cell<bool>,
    listeners: Emitter<String>,
    watches: Rc<RefCell<Vec<DesktopWatchChange>>>,
    ensure_calls: Cell<usize>,
    status: RefCell<DesktopHostStatus>,
    ensure: RefCell<Ensure>,
    /// The box's live desktop sessions (its tmux). A "reboot" clears them without any exit file.
    sessions: RefCell<IndexSet<String>>,
    /// Windows its sessions have besides the host's.
    app_windows: RefCell<Vec<String>>,
    /// Sessions killed, in order.
    killed: RefCell<Vec<String>>,
    /// Every group signal sent into the box, with the owner check it carried.
    signals: RefCell<Vec<Signalled>>,
    /// Resolved when a signal is lost: sent while the link is down.
    signal_lost: RefCell<Option<Deferred<()>>>,
    /// The host does not write `ready` on its own (a slow start).
    slow_host: Cell<bool>,
    /// Runs once, right after a host session starts.
    on_host_started: RefCell<Option<Box<dyn FnOnce()>>>,
    on_signal: RefCell<Option<Rc<dyn Fn(i64) -> LocalBoxFuture<'static, ()>>>>,
    /// Runs once, before the box tmux is listed (a slow or failing listing).
    before_list: RefCell<Option<LocalBoxFuture<'static, Result<()>>>>,
    /// Resolved once a reconcile has read a desktop's files (their directory listing comes last).
    after_read: RefCell<Option<Deferred<()>>>,
}
impl FakeBox {
    fn new(appdir: &str) -> Rc<Self> {
        let local = LocalDesktopHost::new(LocalDesktopHostOptions {
            base_env: Some(Rc::new(Env::new)),
            render_node: Some(Rc::new(|| false)),
            tmp_dir: Some(appdir.into()),
            ..LocalDesktopHostOptions::new(appdir, Rc::new(LocalTmux))
        });
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            desktops_dir: format!("{appdir}/box-home/.orquester/desktops"),
            local,
            up: Cell::new(true),
            listeners: Emitter::new(),
            watches: Rc::default(),
            ensure_calls: Cell::new(0),
            status: RefCell::new(READY),
            ensure: RefCell::new(Rc::new(|_, _| Box::pin(async { Ok(READY) }))),
            sessions: RefCell::default(),
            app_windows: RefCell::default(),
            killed: RefCell::default(),
            signals: RefCell::default(),
            signal_lost: RefCell::default(),
            slow_host: Cell::new(false),
            on_host_started: RefCell::default(),
            on_signal: RefCell::default(),
            before_list: RefCell::default(),
            after_read: RefCell::default(),
        })
    }
    fn rc(&self) -> Rc<Self> {
        self.this.upgrade().unwrap()
    }
    fn dir_of(&self, id: &str) -> String {
        format!("{}/{id}", self.desktops_dir)
    }
    fn set_connected(&self, up: bool) {
        self.up.set(up);
        // (The watches are back first: their re-check races the reconnect's reconcile.)
        if up {
            for on_change in self.watches.borrow().clone() {
                on_change(None);
            }
        }
        self.listeners.emit(&"b1".to_owned());
    }
    /// The next listing of the box's tmux waits: that it has begun, and what lets it go on.
    fn holds_list(&self) -> (Promise<()>, Deferred<()>) {
        let (listing, release) = (Deferred::new(), Deferred::new());
        let (listed, released) = (listing.promise(), release.promise());
        self.before_list.replace(Some(Box::pin(async move {
            listing.resolve(());
            released.await;
            Ok(())
        })));
        (listed, release)
    }
    fn ensures(&self, ensure: impl Fn(Rc<dyn Fn(&str)>) -> LocalBoxFuture<'static, Result<DesktopHostStatus>> + 'static) {
        self.ensure.replace(Rc::new(move |on_progress, _| ensure(on_progress)));
    }
    /// The next install runs until it is given up: that it has begun.
    fn installs_until_given_up(&self) -> Promise<()> {
        let started = Deferred::new();
        let begun = started.promise();
        self.ensure.replace(Rc::new(move |_, signal| {
            started.resolve(());
            let given_up = Deferred::new();
            let ended = given_up.promise();
            let already = signal.aborted();
            signal.on_abort(move |_| _ = given_up.resolve(()));
            Box::pin(async move {
                if !already {
                    ended.await;
                }
                Err(rt::Error::new("aborted"))
            })
        }));
        begun
    }
    /// The next signal to arrive: its group and name.
    fn next_signal(&self) -> Promise<(i64, Signal)> {
        let arrived = Deferred::new();
        let arrives = arrived.promise();
        let this = self.this.clone();
        self.on_signal.replace(Some(Rc::new(move |pgid| {
            let sent = this.upgrade().and_then(|this| this.signals.borrow().last().cloned()).unwrap();
            arrived.resolve((pgid, sent.signal));
            Box::pin(async {})
        })));
        arrives
    }
    fn refuses_install(&self, message: &str, hint: &str) {
        let refused = DesktopError::new(409, DESKTOP_UNAVAILABLE_CODE, message).with_hint(Some(hint.into()));
        self.ensures(move |_| {
            let refused = refused.clone();
            Box::pin(async move { Err(refused.into()) })
        });
    }
    /// The install runs until what this answers is resolved.
    fn holds_install(&self) -> Deferred<()> {
        let finish = Deferred::new();
        let finished = finish.promise();
        self.ensures(move |_| {
            let finished = finished.clone();
            Box::pin(async move {
                finished.await;
                Ok(READY)
            })
        });
        finish
    }
    fn signalled(&self, pgid: i64) -> Option<Signalled> {
        self.signals.borrow().iter().find(|signal| signal.pgid == pgid).cloned()
    }
}

/// The box's tmux: sessions come and go; a killed host records host.exit, as its trap does.
#[async_trait(?Send)]
impl DesktopTmux for FakeBox {
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        self.sessions.borrow_mut().insert(opts.name);
        if !self.slow_host.get() {
            atomic_write(&format!("{}/ready", opts.cwd), "42\n").await?;
        }
        let started = self.on_host_started.take();
        if let Some(started) = started {
            started();
        }
        Ok(())
    }
    async fn new_service_window(&self, _opts: NewServiceWindowOptions) -> Result<()> {
        Ok(())
    }
    async fn list_service_sessions(&self, _prefix: &str) -> Result<Vec<String>> {
        let before = self.before_list.take();
        if let Some(before) = before {
            before.await?;
        }
        Ok(self.sessions.borrow().iter().cloned().collect())
    }
    async fn list_service_windows(&self, session: &str) -> Result<Vec<ServiceWindow>> {
        if !self.sessions.borrow().contains(session) {
            return Ok(Vec::new());
        }
        let apps = self.app_windows.borrow().clone();
        let host = ServiceWindow { name: "host".into(), pane_pid: 4242 };
        Ok([host].into_iter().chain(apps.into_iter().map(|name| ServiceWindow { name, pane_pid: 4243 })).collect())
    }
    async fn kill_service_session(&self, name: &str) -> Result<()> {
        self.killed.borrow_mut().push(name.into());
        let was_live = self.sessions.borrow_mut().shift_remove(name);
        if was_live {
            atomic_write(&format!("{}/host.exit", self.dir_of(&name["orqsvc-desktop-".len()..])), "143\n").await?;
        }
        Ok(())
    }
}

/// As a box's watch does: back in place after a reconnect, it reports `None` (check again).
struct BoxWatch {
    watches: Rc<RefCell<Vec<DesktopWatchChange>>>,
    on_change: DesktopWatchChange,
    local: Rc<dyn DesktopWatch>,
}
impl DesktopWatch for BoxWatch {
    fn close(&self) {
        self.watches.borrow_mut().retain(|on_change| !Rc::ptr_eq(on_change, &self.on_change));
        self.local.close();
    }
}

#[async_trait(?Send)]
impl DesktopHost for FakeBox {
    fn box_id(&self) -> Option<&str> {
        Some("b1")
    }
    fn connected(&self) -> bool {
        self.up.get()
    }
    fn tmux(&self) -> Rc<dyn DesktopTmux> {
        self.rc()
    }
    fn parallelism(&self) -> i64 {
        2
    }
    fn desktop_dir(&self, desktop_id: &str) -> String {
        self.dir_of(desktop_id)
    }
    async fn socket_fallback(&self, dir: &str, desktop_id: &str) -> Result<Option<String>> {
        self.local.socket_fallback(dir, desktop_id).await
    }
    async fn scripts(&self) -> Result<DesktopScripts> {
        self.local.scripts().await
    }
    async fn prepare_dirs(&self, dirs: &[String]) -> Result<()> {
        self.local.prepare_dirs(dirs).await
    }
    async fn read_text(&self, path: &str) -> Result<Option<String>> {
        self.local.read_text(path).await
    }
    async fn read_tail(&self, path: &str, bytes: i64) -> Result<String> {
        self.local.read_tail(path, bytes).await
    }
    async fn write_file(&self, path: &str, data: &[u8], mode: u32) -> Result<()> {
        self.local.write_file(path, data, mode).await
    }
    async fn rm(&self, path: &str, options: DesktopRmOptions) -> Result<()> {
        self.local.rm(path, options).await
    }
    async fn exists(&self, path: &str) -> Result<bool> {
        self.local.exists(path).await
    }
    async fn readdir(&self, path: &str) -> Result<Vec<String>> {
        let names = self.local.readdir(path).await;
        if let Some(read) = self.after_read.take() {
            read.resolve(());
        }
        names
    }
    fn watch(&self, dir: &str, on_change: DesktopWatchChange, on_error: DesktopWatchError) -> Result<Rc<dyn DesktopWatch>> {
        let local = self.local.watch(dir, on_change.clone(), on_error)?;
        self.watches.borrow_mut().push(on_change.clone());
        Ok(Rc::new(BoxWatch { watches: self.watches.clone(), on_change, local }))
    }
    async fn signal_group(&self, pgid: i64, signal: Signal, owner: Option<DesktopGroupOwner>) -> Result<()> {
        if !self.up.get() {
            if let Some(lost) = self.signal_lost.take() {
                lost.resolve(());
            }
            return Ok(());
        }
        self.signals.borrow_mut().push(Signalled { pgid, signal, owner });
        let handled = self.on_signal.borrow().as_ref().map(|on_signal| on_signal(pgid));
        if let Some(handled) = handled {
            handled.await;
        }
        Ok(())
    }
    /// Whatever ran there before is not ours any more (a reboot reuses pids).
    async fn leader_belongs_to(&self, _pid: i64, _xauthority: &str) -> Result<bool> {
        Ok(false)
    }
    async fn app_env(&self, options: DesktopAppEnvOptions) -> Result<Env> {
        self.local.app_env(options).await
    }
    fn tracker_options(&self, options: DesktopWindowTrackerOptions) -> DesktopWindowTrackerOptions {
        options
    }
    async fn voxl(&self, options: DesktopVoxlOptions) -> Result<DesktopVoxlStatus> {
        self.local.voxl(options).await
    }
    async fn allocate_port(&self) -> Result<u16> {
        self.local.allocate_port().await
    }
    async fn connect_tcp(&self, port: u16) -> Result<Duplex> {
        self.local.connect_tcp(port).await
    }
}

#[async_trait(?Send)]
impl DesktopBoxes for FakeBox {
    fn host(&self, box_id: &str) -> Option<Rc<dyn DesktopHost>> {
        (box_id == "b1").then(|| self.rc() as Rc<dyn DesktopHost>)
    }
    async fn status(&self, _box_id: &str) -> Result<DesktopHostStatus> {
        Ok(self.status.borrow().clone())
    }
    async fn ensure(&self, _box_id: &str, on_progress: Rc<dyn for<'l> Fn(&'l str)>, signal: Option<AbortSignal>) -> Result<DesktopHostStatus> {
        self.ensure_calls.set(self.ensure_calls.get() + 1);
        let ensure = self.ensure.borrow().clone();
        ensure(on_progress, signal.unwrap()).await
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.listeners.on(move |box_id| listener(box_id))
    }
}

struct Setup {
    temp: TempDir,
    r#box: Rc<FakeBox>,
    manager: Rc<DesktopManager>,
}
impl Setup {
    async fn new() -> Self {
        Self::with(None, None).await
    }
    async fn with(ready_timeout_ms: Option<i64>, stop_grace_ms: Option<i64>) -> Self {
        let temp = temp_dir("orq-desktop-box-");
        rt::fs::mkdir(&temp.join("box-home"), rt::fs::MkdirOptions::RECURSIVE).await.unwrap();
        let r#box = FakeBox::new(temp.path());
        let manager = DesktopManager::new(DesktopManagerOptions {
            boxes: Some(r#box.clone()),
            ready_timeout_ms,
            stop_grace_ms,
            ..options(temp.path(), Rc::new(LocalTmux))
        });
        manager.load().await;
        manager.reattach().await.unwrap();
        Self { temp, r#box, manager }
    }
    async fn index(&self) -> Value {
        self.manager.flush().await;
        json::parse(&rt::fs::read_file_to_string(&desktops_index_path(self.temp.path())).await.unwrap()).unwrap()
    }
    /// A running app with its pgid recorded, as app-run.sh leaves it.
    async fn running_app(&self, id: &str, pgid: i64) -> String {
        let launch = LaunchAppInput { command: "sleep 600".into(), cwd: "/ws/p".into(), env: Env::new() };
        let app_id = self.manager.launch_app(id, launch).await.unwrap().id;
        atomic_write(&format!("{}/apps/{app_id}.pgid", self.r#box.dir_of(id)), &format!("{pgid}\n")).await.unwrap();
        let running = app_id.clone();
        until(&self.manager, id, move |summary| app_is(summary, &running, DesktopAppStatus::Running)).await;
        app_id
    }
    async fn create(&self) -> DesktopSummary {
        self.manager.create(in_box()).await.unwrap()
    }
}
fn in_box() -> CreateDesktopInput {
    CreateDesktopInput { project_path: "/ws/p".into(), project_real_path: "/ws/p".into(), box_id: Some("b1".into()), ..Default::default() }
}
/// The refusal a call failed with.
fn refusal<T>(result: Result<T>) -> DesktopError {
    result.err().expect("refused").downcast_ref::<DesktopError>().expect("a DesktopError").clone()
}
fn is_stopped(summary: &DesktopSummary) -> bool {
    summary.status == DesktopStatus::Stopped
}
fn error_of(summary: &DesktopSummary) -> &str {
    summary.error.as_deref().unwrap_or("")
}

/// a VM desktop whose stack is missing installs it first, its progress in statusDetail, then runs in the box
#[rt::test]
async fn a_missing_stack_is_installed_first() {
    let s = Setup::new().await;
    s.r#box.status.replace(missing());
    let updates: Rc<RefCell<Vec<DesktopSummary>>> = Rc::default();
    let all = updates.clone();
    s.manager.events.updated.on(move |summary| all.borrow_mut().push(summary.clone()));
    let events = s.manager.events.updated.clone();
    s.r#box.ensures(move |on_progress| {
        // The install's lines reach every client (coalesced), trimmed.
        let shown = Deferred::new();
        let seen = shown.promise();
        events.on(move |summary| {
            if summary.status_detail.as_deref() == Some("Setting up openbox …") {
                shown.resolve(());
            }
        });
        Box::pin(async move {
            on_progress("  Setting up openbox …  ");
            seen.await;
            Ok(READY)
        })
    });
    let created = next(&s.manager.events.created);

    let desktop = s.create().await;
    assert_eq!(desktop.status, DesktopStatus::Running, "{:?}", desktop.error);
    assert_eq!(desktop.r#box, Some(DesktopBoxInfo { id: "b1".into(), connected: true }));
    assert_eq!(desktop.status_detail, None);
    assert_eq!(s.r#box.ensure_calls.get(), 1);
    assert_eq!(created.await.status, DesktopStatus::Starting);
    let checking = |summary: &DesktopSummary| {
        summary.status == DesktopStatus::Starting && summary.status_detail.as_ref().is_some_and(|detail| detail.contains("Checking"))
    };
    assert!(updates.borrow().iter().any(checking));
    // The desktop's files are the box's; its record says so.
    let dir = s.r#box.dir_of(&desktop.id);
    assert!(rt::fs::read_file_to_string(&format!("{dir}/ready")).await.unwrap().contains("42"));
    assert_eq!(s.index().await["desktops"][0]["box"], json!({ "id": "b1", "dir": dir }));

    // A box whose stack is there starts without installing.
    s.r#box.status.replace(READY);
    s.create().await;
    assert_eq!(s.r#box.ensure_calls.get(), 1);
    s.manager.shutdown().await;
}

/// an install that cannot happen drops the tab again and answers 409 with its hint
#[rt::test]
async fn an_install_that_cannot_happen_drops_the_tab() {
    let s = Setup::new().await;
    s.r#box.status.replace(missing());
    s.r#box.refuses_install("This VM has no sudo.", "Use a VM image with sudo.");
    let closed = Rc::new(Cell::new(0));
    let count = closed.clone();
    s.manager.events.closed.on(move |_| count.set(count.get() + 1));
    let refused = refusal(s.manager.create(in_box()).await);
    assert_eq!((refused.status, refused.code.as_str()), (409, DESKTOP_UNAVAILABLE_CODE));
    assert_eq!(refused.hint.as_deref(), Some("Use a VM image with sudo."));
    assert_eq!(closed.get(), 1);
    assert!(s.manager.list(None, None).is_empty());
    s.manager.shutdown().await;
}

/// a VM that is not connected refuses new desktops and stops, but not closes
#[rt::test]
async fn a_disconnected_vm_refuses_all_but_a_close() {
    let s = Setup::new().await;
    let desktop = s.create().await;
    let app_id = s.running_app(&desktop.id, 601).await;
    s.r#box.set_connected(false);
    assert!(!s.manager.get(&desktop.id).unwrap().r#box.unwrap().connected);
    assert!(s.manager.vnc_stream(&desktop.id).is_none());
    assert!(s.manager.audio_source(&desktop.id).is_none());
    assert_eq!(refusal(s.manager.create(in_box()).await).code, "DESKTOP_BOX_UNREACHABLE");
    assert_eq!(refusal(s.manager.stop(&desktop.id).await).code, "DESKTOP_BOX_UNREACHABLE");
    let launch = LaunchAppInput { command: "true".into(), cwd: "/ws/p".into(), env: Env::new() };
    assert_eq!(refusal(s.manager.launch_app(&desktop.id, launch).await).code, "DESKTOP_BOX_UNREACHABLE");
    let stop = refusal(s.manager.stop_app(&desktop.id, &app_id, false));
    assert_eq!((stop.status, stop.code.as_str()), (409, "DESKTOP_BOX_UNREACHABLE"));
    s.manager.close(&desktop.id).await.unwrap();
    assert!(s.manager.get(&desktop.id).is_none());
    s.manager.shutdown().await;
}

/// a restart whose install fails leaves the desktop failed with the reason and its hint
#[rt::test]
async fn a_restart_whose_install_fails_says_why() {
    let s = Setup::new().await;
    let id = s.create().await.id;
    let running = refusal(s.manager.restart(&id).await);
    assert_eq!((running.status, running.code.as_str()), (409, "DESKTOP_NOT_STOPPED"));
    s.manager.stop(&id).await.unwrap();
    s.r#box.status.replace(missing());
    s.r#box.refuses_install("The packages could not be installed.", "Check the VM's apt sources.");
    assert_eq!(refusal(s.manager.restart(&id).await).code, DESKTOP_UNAVAILABLE_CODE);
    let failed = s.manager.get(&id).unwrap();
    assert_eq!(failed.status, DesktopStatus::Error);
    assert!(error_of(&failed).contains("could not be installed.\nCheck the VM's apt sources."), "{failed:?}");
    s.r#box.status.replace(READY);
    assert_eq!(s.manager.restart(&id).await.unwrap().status, DesktopStatus::Running);
    s.manager.shutdown().await;
}

/// a VM desktop on a daemon without VM support ends stopped at boot, its record kept
#[rt::test]
async fn without_vm_support_a_vm_desktop_ends_stopped() {
    let first = Setup::new().await;
    let id = first.create().await.id;
    first.manager.flush().await;
    let without_boxes = DesktopManager::new(DesktopManagerOptions { tmp_dir: None, ..options(first.temp.path(), Rc::new(LocalTmux)) });
    without_boxes.load().await;
    assert_eq!(without_boxes.get(&id).unwrap().status, DesktopStatus::Starting);
    let stopped = until(&without_boxes, &id, is_stopped);
    without_boxes.reattach().await.unwrap();
    assert!(error_of(&stopped.await).contains("VMs are not available"));
    without_boxes.flush().await;
    assert_eq!(first.index().await["desktops"][0]["box"]["id"], "b1");
    without_boxes.shutdown().await;
    first.manager.shutdown().await;
}

/// a VM missing only optional packages (sound, a compositor) gets them on the first desktop
#[rt::test]
async fn missing_optional_packages_are_installed_too() {
    let s = Setup::new().await;
    let install_hint = Some("Orquester installs xcompmgr pulseaudio ffmpeg in the box when a desktop opens.".into());
    s.r#box.status.replace(DesktopHostStatus { install_hint, ..READY });
    let desktop = s.create().await;
    assert_eq!(desktop.status, DesktopStatus::Running, "{:?}", desktop.error);
    assert_eq!(s.r#box.ensure_calls.get(), 1);
    s.manager.shutdown().await;
}

/// a stop while the VM installs is not undone when the install ends
#[rt::test]
async fn a_stop_while_the_vm_installs_holds() {
    let s = Setup::new().await;
    s.r#box.status.replace(missing());
    let install = s.r#box.holds_install();
    let created = next(&s.manager.events.created);
    let manager = s.manager.clone();
    let creating = rt::spawn(async move { manager.create(in_box()).await });
    let id = created.await.id;
    assert_eq!(s.manager.stop(&id).await.unwrap().status, DesktopStatus::Stopped);
    install.resolve(());
    assert_eq!(creating.await.unwrap().status, DesktopStatus::Stopped);
    assert_eq!(s.manager.get(&id).unwrap().status, DesktopStatus::Stopped);
    assert!(s.r#box.sessions.borrow().is_empty(), "no host was started after the stop");
    s.manager.shutdown().await;
}

/// a stop or a close while the VM installs gives up the install
#[rt::test]
async fn a_stop_or_a_close_gives_up_the_install() {
    let s = Setup::new().await;
    s.r#box.status.replace(missing());
    let started = s.r#box.installs_until_given_up();
    let manager = s.manager.clone();
    let creating = rt::spawn(async move { manager.create(in_box()).await });
    started.await;
    let id = s.manager.list(None, None)[0].id.clone();
    assert!(is_stopped(&s.manager.stop(&id).await.unwrap()));
    assert!(is_stopped(&creating.await.unwrap()));

    // A restart installs inside the desktop's queue, where the stop would wait for it.
    let restart = || {
        let (started, manager, id) = (s.r#box.installs_until_given_up(), s.manager.clone(), id.clone());
        (started, rt::spawn(async move { manager.restart(&id).await }))
    };
    let (started, restarting) = restart();
    started.await;
    assert!(is_stopped(&s.manager.stop(&id).await.unwrap()));
    assert_eq!(restarting.await.unwrap().error, None);

    // So does a restart that still waits its turn in the queue.
    let (_, queued) = restart();
    assert!(is_stopped(&s.manager.stop(&id).await.unwrap()));
    assert_eq!(queued.await.unwrap().error, None);

    let (started, again) = restart();
    started.await;
    s.manager.close(&id).await.unwrap();
    again.await.unwrap();
    assert!(s.manager.list(None, None).is_empty());
    assert!(s.r#box.sessions.borrow().is_empty());
    s.manager.shutdown().await;
}

/// a link blip while the VM installs leaves the install in charge: the desktop then starts
#[rt::test]
async fn a_link_blip_while_the_vm_installs_changes_nothing() {
    let s = Setup::new().await;
    s.r#box.status.replace(missing());
    let install = s.r#box.holds_install();
    let created = next(&s.manager.events.created);
    let manager = s.manager.clone();
    let creating = rt::spawn(async move { manager.create(in_box()).await });
    let id = created.await.id;
    s.r#box.set_connected(false);
    let reconciled = next(&s.manager.events.updated);
    s.r#box.set_connected(true);
    assert_eq!(reconciled.await.status, DesktopStatus::Starting);
    install.resolve(());
    assert_eq!(creating.await.unwrap().status, DesktopStatus::Running);
    assert_eq!(s.manager.get(&id).unwrap().status, DesktopStatus::Running);
    s.manager.shutdown().await;
}

/// an app launched while the reconnect reconcile reads the VM is not taken for exited
#[rt::test]
async fn an_app_launched_during_the_reconcile_is_not_exited() {
    let s = Setup::new().await;
    let id = s.create().await.id;
    s.r#box.set_connected(false);
    let (listed, release) = s.r#box.holds_list();
    s.r#box.set_connected(true);
    listed.await;
    // The reconcile is reading the box: a launch goes through meanwhile.
    let app_id = s.running_app(&id, 555).await;
    let reconciled = next(&s.manager.events.updated);
    release.resolve(());
    let after = reconciled.await;
    assert_eq!(after.status, DesktopStatus::Running);
    assert!(app_is(&after, &app_id, DesktopAppStatus::Running));
    s.manager.shutdown().await;
}

/// a link blip while the desktop's host starts leaves the host that came up running
#[rt::test]
async fn a_link_blip_while_the_host_starts_leaves_it_running() {
    let s = Setup::new().await;
    s.r#box.slow_host.set(true);
    let (starting, reading) = (Deferred::new(), Deferred::new());
    let (started, read) = (starting.promise(), reading.promise());
    s.r#box.on_host_started.replace(Some(Box::new(move || _ = starting.resolve(()))));
    let created = next(&s.manager.events.created);
    let manager = s.manager.clone();
    let creating = rt::spawn(async move { manager.create(in_box()).await });
    let id = created.await.id;
    started.await;
    // The reconnect reconcile reads the VM while the host's `ready` is not there yet.
    s.r#box.after_read.replace(Some(reading));
    s.r#box.set_connected(false);
    s.r#box.set_connected(true);
    read.await;
    atomic_write(&format!("{}/ready", s.r#box.dir_of(&id)), "42\n").await.unwrap();
    assert_eq!(creating.await.unwrap().status, DesktopStatus::Running);
    let reconciled = next(&s.manager.events.updated).await;
    assert_eq!(reconciled.status, DesktopStatus::Running, "{:?}", reconciled.error);
    assert!(s.r#box.sessions.borrow().contains(&format!("orqsvc-desktop-{id}")));
    s.manager.shutdown().await;
}

/// a restart while the reconnect reconcile reads the VM: a later host crash is still seen
#[rt::test]
async fn a_host_crash_after_a_restart_during_the_reconcile_is_seen() {
    let s = Setup::new().await;
    let id = s.create().await.id;
    s.manager.stop(&id).await.unwrap();
    s.r#box.set_connected(false);
    let (listed, release) = s.r#box.holds_list();
    s.r#box.set_connected(true);
    listed.await;
    assert_eq!(s.manager.restart(&id).await.unwrap().status, DesktopStatus::Running);
    let reconciled = next(&s.manager.events.updated);
    release.resolve(());
    reconciled.await;
    atomic_write(&format!("{}/host.exit", s.r#box.dir_of(&id)), "1\n").await.unwrap();
    let crashed = until(&s.manager, &id, is_stopped).await;
    assert!(error_of(&crashed).contains("The desktop host exited"), "{crashed:?}");
    s.manager.shutdown().await;
}

/// a host crash after a reconnect reconcile that could not read the VM is still seen
#[rt::test]
async fn a_host_crash_after_an_unread_reconcile_is_seen() {
    let s = Setup::new().await;
    let id = s.create().await.id;
    s.r#box.set_connected(false);
    // Once the drop's own pass is over: queued behind it, the reconnect's would be two, and the second reads the VM.
    rt::promise::after_microtasks(10).await;
    s.r#box.before_list.replace(Some(Box::pin(async { Err(Error::new("the listing timed out")) })));
    let resumed = next(&s.manager.events.updated);
    s.r#box.set_connected(true);
    assert_eq!(resumed.await.status, DesktopStatus::Running);
    s.r#box.sessions.borrow_mut().clear();
    atomic_write(&format!("{}/host.exit", s.r#box.dir_of(&id)), "1\n").await.unwrap();
    until(&s.manager, &id, is_stopped).await;
    s.manager.shutdown().await;
}

/// a VM that restarted while out of reach: its running desktop ends stopped, saying so, and no reused pid is signalled
#[rt::test]
async fn a_vm_that_restarted_out_of_reach_ends_the_desktop() {
    let s = Setup::new().await;
    let id = s.create().await.id;
    let app_id = s.running_app(&id, 777).await;
    s.r#box.set_connected(false);
    // The reboot: the session and the processes are gone; nothing wrote host.exit.
    s.r#box.sessions.borrow_mut().clear();
    s.r#box.set_connected(true);
    let stopped = until(&s.manager, &id, is_stopped).await;
    assert!(error_of(&stopped).contains("ended while the VM was out of reach"), "{stopped:?}");
    assert!(stopped.r#box.as_ref().unwrap().connected);
    assert!(app_is(&stopped, &app_id, DesktopAppStatus::Exited));
    assert!(s.r#box.signalled(777).is_none(), "the app's old pgid is someone else's now");
    assert!(s.manager.vnc_stream(&id).is_none());
    s.manager.shutdown().await;
}

/// a VM shut down cleanly while out of reach (its host's trap wrote host.exit): the reconnect says it restarted, not that the host crashed
#[rt::test]
async fn a_vm_shut_down_cleanly_out_of_reach_is_no_host_crash() {
    let s = Setup::new().await;
    let id = s.create().await.id;
    let app_id = s.running_app(&id, 778).await;
    s.r#box.set_connected(false);
    // `sudo reboot`: systemd ends the session, the host's trap records its SIGHUP exit, the VM comes back.
    s.r#box.sessions.borrow_mut().clear();
    atomic_write(&format!("{}/host.exit", s.r#box.dir_of(&id)), "129\n").await.unwrap();
    s.r#box.set_connected(true);
    let stopped = until(&s.manager, &id, is_stopped).await;
    assert!(error_of(&stopped).contains("ended while the VM was out of reach"), "{stopped:?}");
    assert!(!error_of(&stopped).contains("host exited"));
    assert!(app_is(&stopped, &app_id, DesktopAppStatus::Exited));
    assert!(s.r#box.signalled(778).is_none(), "the app's old pgid is someone else's now");
    s.manager.shutdown().await;
}

/// a link blip without a restart: the desktop stays running, reconciled again
#[rt::test]
async fn a_link_blip_leaves_the_desktop_running() {
    let s = Setup::new().await;
    let id = s.create().await.id;
    s.r#box.set_connected(false);
    assert!(!s.manager.get(&id).unwrap().r#box.unwrap().connected);
    // The reconcile on reconnect ends with an update of the desktop.
    let reconciled = next(&s.manager.events.updated);
    s.r#box.set_connected(true);
    let back = reconciled.await;
    assert_eq!(back.status, DesktopStatus::Running);
    assert_eq!(back.error, None);
    assert_eq!(*s.r#box.killed.borrow(), [format!("orqsvc-desktop-{id}")], "only the stale-session kill before the start");
    s.manager.shutdown().await;
}

/// a host that came up after its start timed out on a dropped link is killed on the next connect; the desktop stays failed
#[rt::test]
async fn a_host_that_came_up_too_late_is_killed_on_the_next_connect() {
    let s = Setup::with(Some(300), None).await;
    s.r#box.slow_host.set(true);
    let r#box = s.r#box.clone();
    s.r#box.on_host_started.replace(Some(Box::new(move || r#box.set_connected(false))));
    let desktop = s.create().await;
    assert_eq!(desktop.status, DesktopStatus::Error);
    let session = format!("orqsvc-desktop-{}", desktop.id);
    assert!(s.r#box.sessions.borrow().contains(&session), "nothing could be killed while the VM was away");
    // It came up after all.
    let dir = s.r#box.dir_of(&desktop.id);
    atomic_write(&format!("{dir}/ready"), "42\n").await.unwrap();
    // Reconciliation completes even when cleanup fails; then inspect its outcome.
    let reconciled = next(&s.manager.events.updated);
    s.r#box.set_connected(true);
    reconciled.await;
    assert!(s.r#box.killed.borrow().contains(&session));
    assert!(!s.r#box.sessions.borrow().contains(&session));
    assert_eq!(s.manager.get(&desktop.id).unwrap().status, DesktopStatus::Error);
    assert_eq!(s.r#box.signalled(4242).unwrap().owner, Some(DesktopGroupOwner::Argument(dir)));
    s.manager.shutdown().await;
}

/// a stop asked for before the app's pgid is known is applied when the reconcile finds the pgid
#[rt::test]
async fn a_stop_before_the_pgid_is_known_survives_the_reconcile() {
    let s = Setup::new().await;
    let id = s.create().await.id;
    let launch = LaunchAppInput { command: "sleep 600".into(), cwd: "/ws/p".into(), env: Env::new() };
    let app_id = s.manager.launch_app(&id, launch).await.unwrap().id;
    s.r#box.app_windows.borrow_mut().push(format!("app-{app_id}"));
    s.manager.shutdown().await;

    // The next daemon run reads the VM while the app still starts.
    let boxes = Some(s.r#box.clone() as Rc<dyn DesktopBoxes>);
    let next = DesktopManager::new(DesktopManagerOptions { boxes, ..options(s.temp.path(), Rc::new(LocalTmux)) });
    next.load().await;
    let (listed, release) = s.r#box.holds_list();
    next.reattach().await.unwrap();
    listed.await;
    next.stop_app(&id, &app_id, true).unwrap();
    atomic_write(&format!("{}/apps/{app_id}.pgid", s.r#box.dir_of(&id)), "911\n").await.unwrap();
    let signalled = s.r#box.next_signal();
    release.resolve(());
    assert_eq!(signalled.await, (911, SIGKILL));
    next.shutdown().await;
}

/// the SIGKILL due after an app's stop, lost with the VM's link, is sent once the VM is back
#[rt::test]
async fn a_kill_lost_with_the_link_is_sent_once_the_vm_is_back() {
    let s = Setup::with(None, Some(1)).await;
    let id = s.create().await.id;
    let app_id = s.running_app(&id, 912).await;
    s.r#box.app_windows.borrow_mut().push(format!("app-{app_id}"));
    let lost = Deferred::new();
    let was_lost = lost.promise();
    s.r#box.signal_lost.replace(Some(lost));
    // The link drops right after the SIGTERM.
    let box_away = s.r#box.clone();
    s.r#box.on_signal.replace(Some(Rc::new(move |_| {
        box_away.set_connected(false);
        Box::pin(async {})
    })));
    s.manager.stop_app(&id, &app_id, false).unwrap();
    was_lost.await;
    let signalled = s.r#box.next_signal();
    s.r#box.set_connected(true);
    assert_eq!(signalled.await, (912, SIGKILL));
    assert_eq!(s.manager.get(&id).unwrap().status, DesktopStatus::Running);
    s.manager.shutdown().await;
}

/// every signal into a VM carries the owner check: app stops, teardown, the host's group
#[rt::test]
async fn every_signal_into_a_vm_carries_the_owner_check() {
    let s = Setup::new().await;
    let id = s.create().await.id;
    let dir = s.r#box.dir_of(&id);
    let app_id = s.running_app(&id, 901).await;
    let app_ids: Rc<RefCell<HashMap<i64, String>>> = Rc::new(RefCell::new([(901, app_id.clone())].into()));
    // The app wrapper records its exit after a signal, just as it does in the VM.
    let (known, apps_dir) = (app_ids.clone(), format!("{dir}/apps"));
    s.r#box.on_signal.replace(Some(Rc::new(move |pgid| {
        let exit = known.borrow().get(&pgid).map(|app_id| format!("{apps_dir}/{app_id}.exit"));
        Box::pin(async move {
            if let Some(exit) = exit {
                atomic_write(&exit, "137\n").await.unwrap();
            }
        })
    })));
    s.manager.stop_app(&id, &app_id, true).unwrap();
    until(&s.manager, &id, move |summary| app_is(summary, &app_id, DesktopAppStatus::Exited)).await;
    let second = s.running_app(&id, 902).await;
    app_ids.borrow_mut().insert(902, second);
    s.manager.close(&id).await.unwrap();
    assert!(s.r#box.signals.borrow().len() >= 3);
    for signal in s.r#box.signals.borrow().iter() {
        assert!(signal.owner.is_some(), "{signal:?}");
    }
    assert_eq!(s.r#box.signalled(901).unwrap().owner, Some(DesktopGroupOwner::Environ(format!("XAUTHORITY={dir}/Xauthority"))));
    assert_eq!(s.r#box.signalled(4242).unwrap().owner, Some(DesktopGroupOwner::Argument(dir)));
    s.manager.shutdown().await;
}
