//! Port of apps/daemon/src/boxes/remote/desktop/vm-desktop.integration.test.ts
//!
//! A whole VM desktop, for real, through the box seam: the "box" is this machine ([`local_box_connection`]: exec = local child processes, fs = the local
//! files, watches = `fs::watch`, unix channels = local sockets), so Xvnc, Openbox, the apps and the audio encoder run as they would in a Linux VM, reached
//! only through [`BoxConnection`]. Its tmux is a throwaway `tmux -L` server, never the daemon's, and its home a temp dir. Every wait is an event with a
//! timeout. Each test has a box of its own, instead of sharing one.
use super::*;
use crate::boxes::remote::gui::BoxBrowserRuntime;
use orq_api_5::api_pkg::{BoxOs, DesktopAppStatus, DesktopAudioStateMessage, DesktopStatus, DesktopSummary, DesktopWindow, DesktopWindowAction};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_remote_1::boxes::remote::exec::testing::{FakeBoxes, box_record, fake_boxes};
use orq_config_3::config_pkg::{desktops_index_path, desktops_runtime_dir};
use orq_desktops_1::desktops::audio::{DesktopAudioHub, DesktopAudioHubOptions, DesktopAudioSink, DesktopAudioSource};
use orq_desktops_1::desktops::host_status::{DesktopHostProbe, DesktopHostProbeOptions, resolve_tool};
use orq_desktops_1::desktops::manager::{CreateDesktopInput, DesktopManager, DesktopManagerOptions, HostStatusFn, LaunchAppInput, RequestedDesktopSize};
use orq_root_5::tmux::{Tmux, tmux_available, tmux_version_ok};
use rt::console::Logger;
use rt::fs::{self, MkdirOptions, RmOptions, WatchOptions, sync};
use rt::process::{SIGKILL, SIGTERM, SpawnSyncOptions, kill, spawn_sync};
use rt::stream::{Bytes, Duplex};
use rt::testing::{TempDir, temp_dir};
use rt::time::timeout;
use rt::{Deferred, re};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};

const BOX_ID: &str = "vm-desktop-it";
const WAIT_MS: i64 = 20_000;

/// Why this host cannot run these, or `None`.
fn skip_reason() -> Option<String> {
    let missing: Vec<&str> = ["Xvnc", "openbox", "dbus-daemon", "tmux", "xterm"].into_iter().filter(|tool| resolve_tool(tool, None).is_none()).collect();
    if !missing.is_empty() {
        return Some(format!("missing {}", missing.join(", ")));
    }
    (!tmux_available() || !tmux_version_ok()).then(|| "tmux ≥ 3.2 unavailable".into())
}

/// The stack is this machine's: the installer reports it as found (the real one is tested in remote/gui).
struct FoundInstaller(DesktopHostStatus);
#[async_trait(?Send)]
impl BoxGuiInstaller for FoundInstaller {
    async fn desktop_status(&self, _connection: Rc<dyn BoxConnection>, _options: BoxGuiStatusOptions) -> Result<DesktopHostStatus> {
        Ok(self.0.clone())
    }
    async fn ensure_desktop(&self, _connection: Rc<dyn BoxConnection>, _options: BoxGuiInstallOptions) -> Result<DesktopHostStatus> {
        Ok(self.0.clone())
    }
    async fn ensure_browser(&self, _connection: Rc<dyn BoxConnection>, _options: BoxGuiInstallOptions) -> Result<BoxBrowserRuntime> {
        Err(Error::new("not used here"))
    }
    fn forget(&self, _box_id: &str) {}
}

struct ErrorsOnly;
impl Logger for ErrorsOnly {
    fn error(&self, line: &str) {
        eprintln!("{line}");
    }
}

struct FirstPacket(Deferred<Bytes>);
impl DesktopAudioSink for FirstPacket {
    fn send(&self, packet: Bytes) -> Result<()> {
        self.0.resolve(packet);
        Ok(())
    }
    fn buffered_amount(&self) -> usize {
        0
    }
    fn send_state(&self, _state: &DesktopAudioStateMessage) -> Result<()> {
        Ok(())
    }
}

/// `tmux -L <server> <args>`: its code and stdout.
fn box_tmux(server: &str, args: &[&str]) -> (i64, String) {
    let args: Vec<&str> = ["-L", server].into_iter().chain(args.iter().copied()).collect();
    let result = spawn_sync("tmux", &args, SpawnSyncOptions::default()).unwrap();
    (result.status.unwrap_or(1), String::from_utf8_lossy(&result.stdout).into_owned())
}

/// The box, the daemon's appdir and its manager; dropping it takes down whatever is left.
struct Vm {
    _temp: TempDir,
    appdir: String,
    home: String,
    project: String,
    tmux_server: String,
    connection: Rc<LocalBoxConnection>,
    boxes: FakeBoxes,
    host_status: DesktopHostStatus,
    audio: Rc<DesktopAudioHub>,
    manager: RefCell<Rc<DesktopManager>>,
    /// Every process group the desktops ever had (hosts and apps): checked after close, killed at the end.
    groups: RefCell<HashSet<i64>>,
}
impl Drop for Vm {
    fn drop(&mut self) {
        self.audio.shutdown();
        box_tmux(&self.tmux_server, &["kill-server"]);
        // tmux's own `-L` socket path; a server that died without cleaning up leaves it behind.
        let sockets = rt::env::get("TMUX_TMPDIR").filter(|dir| !dir.is_empty()).unwrap_or_else(|| "/tmp".into());
        _ = sync::rm(&format!("{sockets}/tmux-{}/{}", rt::process::getuid(), self.tmux_server), RmOptions::FORCE);
        // Belt and braces: nothing of the desktops may outlive the test run.
        for pgid in self.groups.borrow().iter().filter(|pgid| **pgid > 1) {
            _ = kill(-pgid, SIGKILL);
        }
    }
}
impl Vm {
    /// `None`, saying why, where the tools are missing.
    async fn new() -> Option<Self> {
        static SERVERS: AtomicU32 = AtomicU32::new(0);
        if let Some(reason) = skip_reason() {
            eprintln!("skipped: {reason}");
            return None;
        }
        let temp = temp_dir("orq-vmdesk-it-");
        let appdir = sync::realpath(temp.path()).unwrap();
        let (home, project) = (format!("{appdir}/home"), format!("{appdir}/ws/proj"));
        sync::mkdir(&home, MkdirOptions::RECURSIVE).unwrap();
        sync::mkdir(&project, MkdirOptions::RECURSIVE).unwrap();
        sync::mkdir(&desktops_runtime_dir(&appdir), MkdirOptions::RECURSIVE.mode(0o700)).unwrap();
        let host_status = DesktopHostProbe::new(DesktopHostProbeOptions::default()).status().await.unwrap();
        let connection = local_box_connection(LocalBoxConnectionOptions {
            box_id: Some(BOX_ID.into()),
            sys: BoxSysInfoOverrides { os: Some(BoxOs::Linux), home: Some(home.clone()), tmux: Some(true), ..Default::default() },
            watch: true,
            drop_channels_on_disconnect: true,
            ..Default::default()
        });
        let boxes = fake_boxes();
        boxes.add(box_record(BOX_ID, |_| {}), None);
        boxes.set_connection(BOX_ID, Some(connection.clone()));
        let audio = DesktopAudioHub::new(DesktopAudioHubOptions { stop_grace_ms: Some(0), ..Default::default() });
        let tmux_server = format!("orq-vmdesk-it-{}-{}", std::process::id(), SERVERS.fetch_add(1, Ordering::Relaxed));
        let manager = make_manager(&appdir, &tmux_server, &boxes, &host_status, &audio);
        let vm = Self {
            _temp: temp,
            appdir,
            home,
            project,
            tmux_server,
            connection,
            boxes,
            host_status,
            audio,
            manager: RefCell::new(manager),
            groups: RefCell::default(),
        };
        vm.manager().load().await;
        vm.manager().reattach().await.unwrap();
        Some(vm)
    }
    fn manager(&self) -> Rc<DesktopManager> {
        self.manager.borrow().clone()
    }
    /// The next daemon run's manager, over the same files.
    fn next_manager(&self) {
        self.manager.replace(make_manager(&self.appdir, &self.tmux_server, &self.boxes, &self.host_status, &self.audio));
    }
    fn set_link(&self, connected: bool) {
        self.connection.set_connected(connected);
        self.boxes.emit_connection(BOX_ID, connected);
    }
    fn sessions(&self) -> Vec<String> {
        let (code, stdout) = box_tmux(&self.tmux_server, &["list-sessions", "-F", "#{session_name}"]);
        if code == 0 { stdout.split('\n').filter(|name| !name.is_empty()).map(str::to_owned).collect() } else { vec![] }
    }
    /// The pane pid of the desktop's host window, noted as one of its groups.
    fn note_host(&self, id: &str) -> i64 {
        let (_, stdout) = box_tmux(&self.tmux_server, &["list-windows", "-t", &format!("=orqsvc-desktop-{id}"), "-F", "#{pane_pid} #{window_name}"]);
        let line = stdout.split('\n').find(|line| line.ends_with(" host")).unwrap_or_else(|| panic!("host window of {id}"));
        let pid = line.split(' ').next().unwrap().parse().unwrap();
        self.groups.borrow_mut().insert(pid);
        pid
    }
    /// The app's process group, noted.
    async fn note_app(&self, id: &str, app_id: &str) -> i64 {
        let pgid = fs::read_file_to_string(&format!("{}/apps/{app_id}.pgid", self.dir(id))).await.unwrap().trim().parse().unwrap();
        self.groups.borrow_mut().insert(pgid);
        pgid
    }
    fn dir(&self, id: &str) -> String {
        format!("{}/.orquester/desktops/{id}", self.home)
    }
    async fn create(&self, title: Option<&str>, size: Option<RequestedDesktopSize>) -> DesktopSummary {
        let manager = self.manager();
        let created = manager.create(CreateDesktopInput {
            project_path: self.project.clone(),
            project_real_path: self.project.clone(),
            title: title.map(str::to_owned),
            size,
            box_id: Some(BOX_ID.into()),
            ..Default::default()
        });
        let created = created.await.unwrap();
        assert_eq!(created.status, DesktopStatus::Running, "{:?}", created.error);
        created
    }
    async fn launch(&self, id: &str, command: &str, env: &[(&str, &str)]) -> Result<String> {
        let env = env.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect();
        let manager = self.manager();
        Ok(manager.launch_app(id, LaunchAppInput { command: command.into(), cwd: self.project.clone(), env }).await?.id)
    }
    /// Launch, wait until it runs, and note its group: the app's id and group.
    async fn launch_running(&self, id: &str, command: &str, env: &[(&str, &str)]) -> (String, i64) {
        let app_id = self.launch(id, command, env).await.unwrap();
        self.until_app(id, &app_id, DesktopAppStatus::Running).await;
        let pgid = self.note_app(id, &app_id).await;
        (app_id, pgid)
    }
    /// The desktop's summary once `predicate` holds: checked now, then on every update.
    async fn until(&self, id: &str, predicate: impl Fn(&DesktopSummary) -> bool + 'static) -> DesktopSummary {
        let manager = self.manager();
        if let Some(current) = manager.get(id).filter(|current| predicate(current)) {
            return current;
        }
        let found = Deferred::new();
        let (promise, wanted) = (found.promise(), id.to_owned());
        let listener = manager.events.updated.on(move |summary| {
            if summary.id == wanted && predicate(summary) {
                found.resolve(summary.clone());
            }
        });
        let summary = timeout(WAIT_MS, promise).await.unwrap_or_else(|| panic!("timed out waiting for an update, last: {:?}", manager.get(id)));
        listener.off();
        summary
    }
    async fn until_app(&self, id: &str, app_id: &str, status: DesktopAppStatus) -> DesktopSummary {
        let app_id = app_id.to_owned();
        self.until(id, move |summary| app_is(summary, &app_id, status)).await
    }
    /// The window the app owns: in the summary now, or from the next `windows` event, or `updated` summary (a tracker that just (re)started reports
    /// its first list there), that has it.
    async fn window_of(&self, id: &str, app_id: &str) -> DesktopWindow {
        let owner = app_id.to_owned();
        let find = move |windows: &[DesktopWindow]| windows.iter().find(|window| window.app_id.as_ref() == Some(&owner)).cloned();
        let manager = self.manager();
        if let Some(window) = manager.get(id).and_then(|desktop| find(&desktop.windows)) {
            return window;
        }
        let found = Deferred::new();
        let (listed, updated, find_updated) = (found.clone(), found.clone(), find.clone());
        let (list_id, update_id) = (id.to_owned(), id.to_owned());
        let on_windows = manager.events.windows.on(move |payload| {
            if let Some(window) = find(&payload.windows).filter(|_| payload.desktop_id == list_id) {
                listed.resolve(window);
            }
        });
        let on_updated = manager.events.updated.on(move |summary| {
            if let Some(window) = find_updated(&summary.windows).filter(|_| summary.id == update_id) {
                updated.resolve(window);
            }
        });
        let window = timeout(WAIT_MS, found.promise()).await.unwrap_or_else(|| panic!("timed out waiting for the window of app {app_id}"));
        on_windows.off();
        on_updated.off();
        window
    }
    /// The desktop's VNC stream opens and greets.
    async fn assert_rfb(&self, id: &str) {
        let open = self.manager().vnc_stream(id).expect("a running VM desktop has a VNC stream");
        let stream = open().await.unwrap();
        let greeting = read_bytes(&stream, 12).await;
        stream.destroy();
        assert!(re!(r"^RFB 003\.00\d\n$").test(&greeting), "{greeting:?}");
    }
    fn live_members(&self) -> Vec<String> {
        live_members(&self.groups.borrow())
    }
}

fn app_is(summary: &DesktopSummary, app_id: &str, status: DesktopAppStatus) -> bool {
    summary.apps.iter().any(|app| app.id == app_id && app.status == status)
}
fn linked(summary: &DesktopSummary) -> Option<bool> {
    summary.r#box.as_ref().map(|at| at.connected)
}

fn make_manager(appdir: &str, tmux_server: &str, boxes: &FakeBoxes, status: &DesktopHostStatus, audio: &Rc<DesktopAudioHub>) -> Rc<DesktopManager> {
    // This machine's desktops: none here; its tmux is a throwaway server too.
    let tmux = Rc::new(Tmux::new(&format!("{appdir}/host-tmux.sock")));
    let installer = Rc::new(FoundInstaller(status.clone()));
    let deps = BoxDesktopsDeps { tmux_server: Some(tmux_server.into()), ..BoxDesktopsDeps::new(boxes.registry.clone(), boxes.hub.clone(), installer) };
    let status = status.clone();
    let host_status: HostStatusFn = Rc::new(move || {
        let status = status.clone();
        Box::pin(async move { Ok(status) })
    });
    DesktopManager::new(DesktopManagerOptions {
        audio: Some(audio.clone()),
        boxes: Some(BoxDesktops::new(deps)),
        logger: Some(Rc::new(ErrorsOnly)),
        ..DesktopManagerOptions::new(appdir, desktops_index_path(appdir), tmux, host_status)
    })
}

/// Resolves once `done()` holds, re-checked on every change in `dir`; panics after [`WAIT_MS`].
async fn until_in_dir(dir: &str, done: impl Fn() -> bool + 'static, label: &str) {
    let done = Rc::new(done);
    let found = Deferred::new();
    let (checks, resolved) = (done.clone(), found.clone());
    let watcher = fs::watch(dir, WatchOptions { recursive: true, ..Default::default() }, move |_| {
        if checks() {
            resolved.resolve(());
        }
    });
    let watcher = watcher.unwrap();
    if done() {
        found.resolve(());
    }
    timeout(WAIT_MS, found.promise()).await.unwrap_or_else(|| panic!("timed out waiting for {label}"));
    watcher.close();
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

/// Read from `stream` until `bytes` bytes arrived.
async fn read_bytes(stream: &Duplex, bytes: usize) -> String {
    let read: Deferred<Result<String>> = Deferred::new();
    let buffered: RefCell<Vec<u8>> = RefCell::default();
    let (enough, failed) = (read.clone(), read.clone());
    stream.on_data(move |chunk| {
        buffered.borrow_mut().extend_from_slice(chunk);
        if let Some(greeting) = buffered.borrow().get(..bytes) {
            enough.resolve(Ok(greeting.iter().map(|byte| char::from(*byte)).collect()));
        }
    });
    stream.once_error(move |error| _ = failed.reject(error.clone()));
    timeout(10_000, read.promise()).await.expect("timed out reading the RFB greeting").unwrap()
}
fn refusal<T: std::fmt::Debug>(result: Result<T>) -> String {
    result.unwrap_err().code().unwrap_or_default().to_owned()
}

/// a Linux box desktop supports RFB, apps, reconnects, restarts and complete teardown
#[rt::test]
async fn a_linux_box_desktop_supports_rfb_apps_reconnects_restarts_and_teardown() {
    let Some(vm) = Vm::new().await else { return };
    let created = vm.create(Some("VM"), Some(RequestedDesktopSize { width: 1024.0, height: 768.0 })).await;
    let id = created.id.as_str();
    assert_eq!(created.r#box.as_ref().map(|at| (at.id.as_str(), at.connected)), Some((BOX_ID, true)));
    assert!(created.display.is_some());
    assert!(sync::exists(&format!("{}/vnc.sock", vm.dir(id))), "the RFB socket is in the box user's desktop dir");
    assert!(sync::exists(&format!("{}/Xauthority", vm.dir(id))));
    // Nothing of it on the daemon's side: its runtime dir stays empty, and the relay has no local path.
    assert_eq!(sync::readdir(&desktops_runtime_dir(&vm.appdir)).unwrap(), Vec::<String>::new());
    assert_eq!(vm.manager().vnc_socket_path(id), None);
    assert_eq!(vm.sessions(), [format!("orqsvc-desktop-{id}")]);
    vm.note_host(id);
    vm.assert_rfb(id).await;

    {
        let (app_id, _) = vm.launch_running(id, "xterm -e cat", &[("ORQ_IT_VALUE", "x")]).await;
        let window = vm.window_of(id, &app_id).await;
        assert!(window.wm_class.as_ref().is_some_and(|class| class.to_lowercase().contains("xterm")), "{:?}", window.wm_class);
        // The env file was consumed in the box.
        assert!(!sync::exists(&format!("{}/apps/{app_id}.env", vm.dir(id))));

        vm.manager().window_action(id, &window.id, DesktopWindowAction::Close).await.unwrap();
        assert_eq!(vm.until_app(id, &app_id, DesktopAppStatus::Exited).await.status, DesktopStatus::Running);
    }

    // Opus packets reach a subscriber through the box link
    if vm.host_status.audio_available {
        let Some(DesktopAudioSource::Pulse { pulse_socket_path, spawn: Some(spawn) }) = vm.manager().audio_source(id) else {
            panic!("a VM desktop with audio has its encoder in the VM")
        };
        let first = Deferred::new();
        let subscription = vm.audio.subscribe(id, &pulse_socket_path, Rc::new(FirstPacket(first.clone())), Some(spawn));
        let packet = timeout(WAIT_MS, first.promise()).await.expect("timed out waiting for an audio packet");
        subscription.off();
        assert_eq!(packet[0], 1, "a framed Opus packet");
        vm.audio.stop_desktop(id);
    } else {
        eprintln!("skipped: no audio on this machine");
    }

    {
        let (app_id, pgid) = vm.launch_running(id, "sleep 600", &[]).await;

        vm.set_link(false);
        let outage = vm.until(id, |desktop| linked(desktop) == Some(false)).await;
        assert_eq!(outage.status, DesktopStatus::Running, "the desktop keeps running in the box");
        assert!(vm.manager().vnc_stream(id).is_none());
        assert_eq!(refusal(vm.launch(id, "true", &[]).await), "DESKTOP_BOX_UNREACHABLE");
        assert_eq!(refusal(vm.manager().stop(id).await), "DESKTOP_BOX_UNREACHABLE");
        // The app ends while nobody watches.
        kill(-pgid, SIGTERM).unwrap();
        let exit_file = format!("{}/apps/{app_id}.exit", vm.dir(id));
        until_in_dir(&format!("{}/apps", vm.dir(id)), move || sync::exists(&exit_file), "the app's exit file").await;
        assert!(app_is(&vm.manager().get(id).unwrap(), &app_id, DesktopAppStatus::Running), "unseen while the link is down");

        vm.set_link(true);
        let ended = app_id.clone();
        let back = vm.until(id, move |desktop| linked(desktop) == Some(true) && app_is(desktop, &ended, DesktopAppStatus::Exited)).await;
        assert_eq!(back.status, DesktopStatus::Running);
        // The window tracker is back: a new app's window is mapped again.
        let (again, _) = vm.launch_running(id, "xterm -e cat", &[]).await;
        vm.window_of(id, &again).await;
        vm.manager().stop_app(id, &again, true).unwrap();
        vm.until_app(id, &again, DesktopAppStatus::Exited).await;
    }

    {
        let display = vm.manager().get(id).unwrap().display;
        vm.manager().flush().await;
        vm.manager().shutdown().await;
        vm.set_link(false);
        vm.next_manager();
        vm.manager().load().await;
        vm.manager().reattach().await.unwrap();
        let waiting = vm.manager().get(id).unwrap();
        assert_eq!(waiting.status, DesktopStatus::Starting);
        assert_eq!(linked(&waiting), Some(false));
        assert!(waiting.status_detail.as_ref().is_some_and(|detail| detail.contains("VM")), "{:?}", waiting.status_detail);
        vm.set_link(true);
        let summary = vm.until(id, |desktop| desktop.status == DesktopStatus::Running).await;
        assert_eq!(summary.display, display);
        assert_eq!(linked(&summary), Some(true));
        assert!(summary.apps.iter().all(|app| app.status == DesktopAppStatus::Exited));
        vm.assert_rfb(id).await;
    }

    {
        let pane = vm.note_host(id);
        let (_, server_pid) = box_tmux(&vm.tmux_server, &["list-sessions", "-F", "#{pid}"]);
        vm.set_link(false);
        // The restart: every process of the desktop dies at once (no trap runs, nothing writes host.exit), and so does the box's tmux server.
        kill(-pane, SIGKILL).unwrap();
        kill(server_pid.split('\n').next().unwrap().parse().unwrap(), SIGKILL).unwrap();
        assert!(!sync::exists(&format!("{}/host.exit", vm.dir(id))));
        assert_eq!(vm.manager().get(id).unwrap().status, DesktopStatus::Running, "unseen while the link is down");

        vm.set_link(true);
        let stopped = vm.until(id, |desktop| desktop.status == DesktopStatus::Stopped).await;
        assert!(stopped.error.as_ref().is_some_and(|error| error.contains("ended while the VM was out of reach")), "{:?}", stopped.error);
        assert!(vm.manager().vnc_stream(id).is_none());

        let again = vm.manager().restart(id).await.unwrap();
        assert_eq!(again.status, DesktopStatus::Running, "{:?}", again.error);
        vm.note_host(id);
    }

    vm.launch_running(id, "sleep 600", &[]).await;
    assert!(!vm.live_members().is_empty(), "the desktop's processes are running before close");
    vm.manager().close(id).await.unwrap();
    assert!(vm.manager().get(id).is_none());
    assert!(!sync::exists(&vm.dir(id)));
    assert_eq!(vm.sessions(), Vec::<String>::new());
    assert_eq!(vm.live_members(), Vec::<String>::new());
    vm.manager().shutdown().await;
}

/// 8. a desktop closed while its VM is away is reaped there once the VM is back
#[rt::test]
async fn a_desktop_closed_while_its_vm_is_away_is_reaped_later() {
    let Some(vm) = Vm::new().await else { return };
    let id = vm.create(None, None).await.id;
    vm.note_host(&id);
    vm.launch_running(&id, "sleep 600", &[]).await;

    vm.set_link(false);
    vm.manager().close(&id).await.unwrap();
    assert!(vm.manager().get(&id).is_none());
    assert_eq!(vm.sessions(), [format!("orqsvc-desktop-{id}")], "nothing could be reached meanwhile");

    vm.set_link(true);
    // The reap removes the dir last, after the app's group (out of the session's reach) and the session.
    let dir = vm.dir(&id);
    until_in_dir(&format!("{}/.orquester/desktops", vm.home), move || !sync::exists(&dir), "the reaped dir").await;
    assert_eq!(vm.sessions(), Vec::<String>::new());
    assert_eq!(vm.live_members(), Vec::<String>::new());
    vm.manager().shutdown().await;
}

/// 9. a desktop whose VM is destroyed ends stopped
#[rt::test]
async fn a_desktop_whose_vm_is_destroyed_ends_stopped() {
    let Some(vm) = Vm::new().await else { return };
    let id = vm.create(None, None).await.id;
    vm.note_host(&id);
    vm.boxes.update(BOX_ID, |record| record.state = "destroyed".into());
    let summary = vm.until(&id, |desktop| desktop.status == DesktopStatus::Stopped).await;
    assert!(summary.error.as_ref().is_some_and(|error| re!(r"VM .*gone").test(error)), "{:?}", summary.error);
    assert_eq!(refusal(vm.manager().restart(&id).await), "DESKTOP_BOX_GONE");
    // The tab can still be closed.
    vm.manager().close(&id).await.unwrap();
    assert!(vm.manager().get(&id).is_none());
    vm.manager().shutdown().await;
}
