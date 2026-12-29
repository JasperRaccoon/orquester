//! Port of apps/daemon/src/desktops/manager.voxl.test.ts
//!
//! The manager's voxl backend against a scripted tmux: the host writes `ready`; the `voxl` window plays voxl as voxl-run.sh would run it (its
//! listen line in `voxl.log` and a `/healthz` on the port it was given), or a voxl that cannot bind its port, or one that exits. The manager's
//! own watches drive everything; no X server, no real voxl.
use super::manager_test::{atomic_write, options, until};
use super::*;
use crate::desktops::voxl_streams::{VoxlLease, VoxlUnavailableError};
use DesktopVoxlStreamState::{Ready, Starting, Unavailable};
use orq_api_5::api_pkg::DesktopVoxlStatus;
use rt::Deferred;
use orq_config_3::config_pkg::desktops_index_path;
use rt::net::{self, Server, ServerOptions};
use rt::process::{ChildProcess, SIGKILL, SIGTERM, SpawnOptions, Stdio, spawn};
use rt::testing::{TempDir, temp_dir};
use rt::time::advance;

fn working_voxl() -> DesktopVoxlStatus {
    let path = Some("/opt/orquester-tools/voxl/0.3.4/voxl".into());
    DesktopVoxlStatus { available: true, version: Some("0.3.4".into()), path, reason: None }
}
fn no_voxl() -> DesktopVoxlStatus {
    DesktopVoxlStatus { available: false, version: None, path: None, reason: Some("voxl is not installed on the server.".into()) }
}
fn answers(status: DesktopVoxlStatus) -> ReadVoxlStatus {
    Rc::new(move || {
        let status = status.clone();
        Box::pin(async move { Ok(status) })
    })
}

/// Above every pid a system gives out.
const NO_PID: i64 = 0x7fff_ffff;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum VoxlBehaviour {
    #[default]
    Listen,
    BindFailsOnce,
    Exits,
}

#[derive(Default)]
struct VoxlTmux {
    sessions: RefCell<Vec<String>>,
    /// Every `voxl` window's argv.
    launches: RefCell<Vec<Vec<String>>>,
    behaviour: Cell<VoxlBehaviour>,
    bind_failed: Cell<bool>,
    /// Pane pid of a listed `voxl` window, the host's beside it; `None`: none is listed, so nothing here is signalled.
    voxl_pane: Cell<Option<i64>>,
    /// How many reads of a session's windows succeed before one fails; `None`: all do.
    window_reads: Cell<Option<usize>>,
    servers: RefCell<Vec<Server>>,
}
#[async_trait(?Send)]
impl DesktopTmux for VoxlTmux {
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        self.sessions.borrow_mut().push(opts.name);
        atomic_write(&format!("{}/ready", opts.cwd), "99\n").await
    }
    async fn new_service_window(&self, opts: NewServiceWindowOptions) -> Result<()> {
        if opts.name != "voxl" {
            return Ok(());
        }
        self.launches.borrow_mut().push(opts.args.clone());
        let dir = &opts.args[1];
        let port: u16 = opts.args.iter().find_map(|arg| arg.strip_prefix("--port=")).unwrap().parse().unwrap();
        let log = format!("{dir}/voxl.log");
        if self.behaviour.get() == VoxlBehaviour::BindFailsOnce && !self.bind_failed.replace(true) {
            let failure = "thread 'main' panicked at src/lib.rs:410:10:\nbind: Os { code: 98, kind: AddrInUse, message: \"Address already in use\" }\n";
            rt::fs::write_file(&log, failure).await?;
            return atomic_write(&format!("{dir}/voxl.exit"), "134\n").await;
        }
        if self.behaviour.get() == VoxlBehaviour::Exits {
            rt::fs::write_file(&log, "[t ERROR voxl] video init failed: X connect: refused\n").await?;
            return atomic_write(&format!("{dir}/voxl.exit"), "1\n").await;
        }
        self.servers.borrow_mut().push(serve_health(port).await?);
        rt::fs::write_file(&log, format!("[t INFO  voxl] listening on http://127.0.0.1:{port}\n")).await
    }
    async fn list_service_sessions(&self, _prefix: &str) -> Result<Vec<String>> {
        Ok(self.sessions.borrow().clone())
    }
    async fn list_service_windows(&self, _session: &str) -> Result<Vec<ServiceWindow>> {
        if let Some(left) = self.window_reads.get() {
            self.window_reads.set(left.checked_sub(1));
            if left == 0 {
                return Err(Error::new("the windows could not be read"));
            }
        }
        let window = |name: &str, pane_pid| ServiceWindow { name: name.to_owned(), pane_pid };
        Ok(self.voxl_pane.get().map(|pane| vec![window("host", NO_PID), window("voxl", pane)]).unwrap_or_default())
    }
    async fn kill_service_session(&self, _name: &str) -> Result<()> {
        Ok(())
    }
}

/// voxl's `/healthz` on `port`. A process another test forks meanwhile holds the port's just-closed listener until it execs (a few ms): the
/// daemon, which spawns on this one thread, never sees that, so the bind is tried again here.
async fn serve_health(port: u16) -> Result<Server> {
    let mut tries = 0;
    loop {
        let server = net::create_server(ServerOptions::default(), |socket| {
            let answered = socket.clone();
            socket.once_data_fn(move |_| answered.end_with("HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok"));
        });
        match server.listen((port, "127.0.0.1")).await {
            Ok(()) => return Ok(server),
            Err(error) if error.code() == Some("EADDRINUSE") && tries < 200 => tries += 1,
            Err(error) => return Err(error),
        }
        // Real time, also where the clock is paused.
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

struct Harness {
    temp: TempDir,
    tmux: Rc<VoxlTmux>,
    options: DesktopManagerOptions,
    manager: Rc<DesktopManager>,
}
impl Harness {
    async fn new(voxl: ReadVoxlStatus) -> Self {
        let temp = temp_dir("orq-desktop-voxl-");
        let tmux = Rc::new(VoxlTmux::default());
        let options = DesktopManagerOptions {
            voxl_status: Some(voxl),
            base_env: Some(Rc::new(|| [("PATH".to_owned(), "/usr/bin:/bin".to_owned())].into())),
            render_node: Some(Rc::new(|| false)),
            ..options(temp.path(), tmux.clone())
        };
        let manager = DesktopManager::new(options.clone());
        manager.load().await;
        Self { temp, tmux, options, manager }
    }
    /// The daemon restarts: another manager finds the desktops still running.
    async fn restart(&mut self) {
        self.manager.shutdown().await;
        self.manager = DesktopManager::new(self.options.clone());
        self.manager.load().await;
        self.manager.reattach().await.unwrap();
    }
    /// A process playing a voxl started before: its window is listed, and its exit is recorded as voxl-run.sh does.
    fn left_voxl(&self, desktop_id: &str) -> ChildProcess {
        let left = spawn("sleep", &["600"], SpawnOptions { detached: true, stdio: Stdio::Ignore.into(), ..Default::default() }).unwrap();
        let exit_file = format!("{}/voxl.exit", desktop_runtime_dir(self.temp.path(), desktop_id));
        left.once_exit(move |_, _| {
            let exit_file = exit_file.clone();
            rt::spawn(async move { atomic_write(&exit_file, "143\n").await.unwrap() }).detach();
        });
        self.tmux.voxl_pane.set(left.pid);
        left
    }
    async fn create(&self, video: Option<DesktopVideoBackend>) -> DesktopSummary {
        let appdir = self.temp.path().to_owned();
        self.manager.create(CreateDesktopInput { project_path: appdir.clone(), project_real_path: appdir, video, ..Default::default() }).await.unwrap()
    }
    async fn until_state(&self, id: &str, state: DesktopVoxlStreamState) -> DesktopSummary {
        until(&self.manager, id, move |summary| summary.voxl.as_ref().is_some_and(|voxl| voxl.state == state)).await
    }
    async fn update(&self, id: &str, video: DesktopVideoBackend) -> DesktopSummary {
        self.manager.update(id, UpdateDesktopRequest { video: Some(video) }).await.unwrap()
    }
    async fn lease(&self, id: &str) -> Result<VoxlLease> {
        self.manager.voxl_upstream(id).unwrap()().await
    }
    fn voxl(&self, id: &str) -> DesktopVoxlStream {
        self.manager.get(id).unwrap().voxl.unwrap()
    }
    fn launches(&self) -> usize {
        self.tmux.launches.borrow().len()
    }
    /// Whether the voxl window `n` was given `arg`.
    fn launched_with(&self, n: usize, arg: &str) -> bool {
        self.tmux.launches.borrow()[n].iter().any(|given| given == arg)
    }
    async fn index(&self) -> String {
        self.manager.flush().await;
        rt::fs::read_file_to_string(&desktops_index_path(self.temp.path())).await.unwrap()
    }
    async fn done(self) {
        self.manager.shutdown().await;
        for server in self.tmux.servers.take() {
            server.close().detach();
        }
    }
}
fn stream(state: DesktopVoxlStreamState) -> DesktopVoxlStream {
    DesktopVoxlStream { state, reason: None }
}
/// The refusal of a viewer: a [`VoxlUnavailableError`], as its text.
fn refused(leased: Result<VoxlLease>) -> String {
    let error = leased.err().expect("refused");
    assert!(error.is::<VoxlUnavailableError>(), "{error:?}");
    error.message().to_owned()
}

/// a new desktop streams with voxl when the host has one, else RFB; a request may name either
#[rt::test]
async fn a_new_desktop_streams_with_voxl_when_the_host_has_one() {
    let with_voxl = Harness::new(answers(working_voxl())).await;
    let desktop = with_voxl.create(None).await;
    assert_eq!(desktop.video, Some(DesktopVideoBackend::Voxl));
    let settled = until(&with_voxl.manager, &desktop.id, |summary| summary.voxl.as_ref().is_none_or(|voxl| voxl.state != Starting)).await;
    assert_eq!(settled.voxl, Some(stream(Ready)));
    let asked = with_voxl.create(Some(DesktopVideoBackend::Rfb)).await;
    assert_eq!((asked.video, asked.voxl), (Some(DesktopVideoBackend::Rfb), None));
    with_voxl.done().await;

    let without = Harness::new(answers(no_voxl())).await;
    let plain = without.create(None).await;
    assert_eq!((plain.video, plain.voxl), (Some(DesktopVideoBackend::Rfb), None));
    without.done().await;
}

/// without a voxl binary a voxl desktop runs on, its stream unavailable with the reason; a viewer is refused
#[rt::test]
async fn without_a_voxl_binary_the_desktop_runs_on() {
    let h = Harness::new(answers(no_voxl())).await;
    let desktop = h.create(Some(DesktopVideoBackend::Voxl)).await;
    assert_eq!(desktop.status, DesktopStatus::Running);
    let summary = h.until_state(&desktop.id, Unavailable).await;
    assert!(summary.voxl.unwrap().reason.unwrap().contains("not installed"));
    assert_eq!(summary.status, DesktopStatus::Running);
    refused(h.lease(&desktop.id).await);
    assert_eq!(h.launches(), 0);
    h.done().await;
}

/// a viewer arriving while the machine's voxl is still being looked for waits for it instead of being refused
#[rt::test]
async fn an_early_viewer_waits_for_the_look_up() {
    let found = Deferred::new();
    let probe = found.promise();
    let h = Harness::new(Rc::new(move || {
        let probe = probe.clone();
        Box::pin(async move { Ok(probe.await) })
    }))
    .await;
    let desktop = h.create(Some(DesktopVideoBackend::Voxl)).await;
    assert_eq!(h.voxl(&desktop.id), stream(Starting));
    let leased = h.manager.voxl_upstream(&desktop.id).unwrap()();
    found.resolve(working_voxl());
    let lease = leased.await.unwrap();
    assert_eq!(h.launches(), 1);
    assert!(h.launched_with(0, &format!("--port={}", lease.port)));
    (lease.release)();
    h.done().await;
}

/// a viewer's wait for voxl is bounded below the browser's wait for hello
#[rt::test(paused)]
async fn a_viewers_wait_for_voxl_is_bounded() {
    let h = Harness::new(Rc::new(|| Box::pin(std::future::pending()))).await;
    let desktop = h.create(Some(DesktopVideoBackend::Voxl)).await;
    let leased = rt::spawn(h.manager.voxl_upstream(&desktop.id).unwrap()());
    advance(30_000).await;
    let outcome = refused(leased.peek().expect("no longer waiting"));
    assert!(outcome.contains("still being checked"), "{outcome}");
    h.done().await;
}

/// PATCH switches the backend without restarting the desktop; it is persisted
#[rt::test]
async fn patch_switches_the_backend_without_a_restart() {
    let h = Harness::new(answers(working_voxl())).await;
    let desktop = h.create(Some(DesktopVideoBackend::Rfb)).await;
    assert_eq!(h.update(&desktop.id, DesktopVideoBackend::Voxl).await.video, Some(DesktopVideoBackend::Voxl));
    assert_eq!(h.until_state(&desktop.id, Ready).await.voxl, Some(stream(Ready)));
    let to_rfb = h.update(&desktop.id, DesktopVideoBackend::Rfb).await;
    assert_eq!((to_rfb.video, to_rfb.voxl), (Some(DesktopVideoBackend::Rfb), None));
    assert!(h.manager.voxl_upstream(&desktop.id).is_none(), "an RFB desktop has no voxl relay");
    assert_eq!(to_rfb.status, DesktopStatus::Running);
    assert_eq!(*h.tmux.sessions.borrow(), [format!("orqsvc-desktop-{}", desktop.id)], "the desktop's host was started once");
    let index = json::parse(&h.index().await).unwrap();
    let record = index["desktops"].as_array().unwrap().iter().find(|record| record["id"] == desktop.id.as_str()).unwrap();
    assert_eq!(record["video"], "rfb");
    h.done().await;
}

/// switching to RFB while the machine's voxl is still being looked for stops one left from before
#[rt::test]
async fn switching_to_rfb_during_the_look_up_stops_a_voxl_left_from_before() {
    let h = Harness::new(Rc::new(|| Box::pin(std::future::pending()))).await;
    let desktop = h.create(Some(DesktopVideoBackend::Voxl)).await;
    let left = h.left_voxl(&desktop.id);
    h.update(&desktop.id, DesktopVideoBackend::Rfb).await;
    let ended = left.signal_code();
    left.kill(SIGKILL);
    assert_eq!(ended, Some(SIGTERM));
    h.done().await;
}

/// switching to RFB stops a voxl left from before a daemon restart whose adoption check failed
#[rt::test]
async fn switching_to_rfb_stops_a_voxl_whose_adoption_check_failed() {
    let mut h = Harness::new(answers(working_voxl())).await;
    let desktop = h.create(Some(DesktopVideoBackend::Voxl)).await;
    let left = h.left_voxl(&desktop.id);
    // The reattach itself reads the session's windows once.
    h.tmux.window_reads.set(Some(1));
    h.restart().await;
    h.until_state(&desktop.id, Ready).await;
    assert_eq!(h.tmux.window_reads.get(), None, "the adoption check failed");
    h.update(&desktop.id, DesktopVideoBackend::Rfb).await;
    let ended = left.signal_code();
    left.kill(SIGKILL);
    assert_eq!(ended, Some(SIGTERM));
    h.done().await;
}

/// the first viewer starts voxl: loopback port, password only in the 0600 env file; voxl's own exit makes the stream unavailable
#[rt::test]
async fn the_first_viewer_starts_voxl() {
    let h = Harness::new(answers(working_voxl())).await;
    let id = h.create(Some(DesktopVideoBackend::Voxl)).await.id;
    h.until_state(&id, Ready).await;
    assert_eq!(h.launches(), 0, "voxl does not run before anyone watches");
    let lease = h.lease(&id).await.unwrap();
    assert_eq!(h.launches(), 1);
    let dir = desktop_runtime_dir(h.temp.path(), &id);
    let env_file = format!("{dir}/voxl.env");
    assert_eq!(rt::fs::stat(&env_file).await.unwrap().mode & 0o777, 0o600);
    let password_line = format!("VOXL_PASSWORD='{}'", lease.password);
    assert!(rt::fs::read_file_to_string(&env_file).await.unwrap().lines().any(|line| line == password_line));
    assert!(!h.tmux.launches.borrow()[0].join(" ").contains(&lease.password), "never in argv");
    assert!(h.launched_with(0, &format!("--port={}", lease.port)));
    assert!(h.launched_with(0, "--addr=127.0.0.1"));
    assert!(!json::stringify(&h.manager.get(&id)).contains(&lease.password), "never in a summary");
    assert!(!h.index().await.contains(&lease.password), "never in desktops.json");
    // A second viewer shares the running voxl.
    let second = h.lease(&id).await.unwrap();
    assert_eq!(second.port, lease.port);
    assert_eq!(h.launches(), 1);

    // voxl exits on its own: the desktop runs on, its viewers fall back to RFB.
    rt::fs::append_file(&format!("{dir}/voxl.log"), "[t ERROR voxl] video init failed: X connect: refused\n").await.unwrap();
    atomic_write(&format!("{dir}/voxl.exit"), "1\n").await.unwrap();
    let after = h.until_state(&id, Unavailable).await;
    assert_eq!(after.status, DesktopStatus::Running);
    let reason = after.voxl.unwrap().reason.unwrap();
    assert!(rt::re!(r"exited \(1\).*X connect: refused").test(&reason), "{reason}");
    (lease.release)();
    (second.release)();
    h.done().await;
}

/// a taken port is retried once with another
#[rt::test]
async fn a_taken_port_is_retried_once() {
    let h = Harness::new(answers(working_voxl())).await;
    h.tmux.behaviour.set(VoxlBehaviour::BindFailsOnce);
    let id = h.create(Some(DesktopVideoBackend::Voxl)).await.id;
    h.until_state(&id, Ready).await;
    let lease = h.lease(&id).await.unwrap();
    assert_eq!(h.launches(), 2);
    assert!(h.launched_with(1, &format!("--port={}", lease.port)));
    assert_eq!(h.voxl(&id), stream(Ready));
    (lease.release)();
    h.done().await;
}

/// after voxl fails the stream is ready again after a cooldown; three failures in a few minutes stop that until Fast is chosen again
#[rt::test(paused)]
#[cfg_attr(target_os = "macos", ignore = "FSEvents takes real time, which the clock of this test does not wait for")]
async fn a_failed_voxl_is_ready_again_after_a_cooldown() {
    const COOLDOWN: u64 = 30_000;
    let h = Harness::new(answers(working_voxl())).await;
    let id = h.create(Some(DesktopVideoBackend::Voxl)).await.id;
    h.until_state(&id, Ready).await;
    let upstream = h.manager.voxl_upstream(&id).unwrap();

    // 1: voxl exits on its own; refused while unavailable, then the next viewer may try again.
    let lease = upstream().await.unwrap();
    atomic_write(&format!("{}/voxl.exit", desktop_runtime_dir(h.temp.path(), &id)), "1\n").await.unwrap();
    h.until_state(&id, Unavailable).await;
    (lease.release)();
    refused(upstream().await);
    assert_eq!(h.launches(), 1);
    advance(COOLDOWN).await;
    assert_eq!(h.voxl(&id), stream(Ready));

    // 2 and 3: voxl fails to start; the third failure is not retried after the cooldown.
    h.tmux.behaviour.set(VoxlBehaviour::Exits);
    let failed = upstream().await.err().unwrap().message().to_owned();
    assert!(failed.contains("exited while starting (1)"), "{failed}");
    advance(COOLDOWN).await;
    assert_eq!(h.voxl(&id).state, Ready);
    refused(upstream().await);
    advance(COOLDOWN).await;
    let given = h.voxl(&id);
    assert_eq!(given.state, Unavailable);
    assert!(given.reason.unwrap().contains("exited while starting"));
    assert_eq!(h.launches(), 3);

    // Fast again (PATCH video: voxl on the voxl desktop) looks for voxl at once.
    h.tmux.behaviour.set(VoxlBehaviour::Listen);
    assert_ne!(h.update(&id, DesktopVideoBackend::Voxl).await.voxl.unwrap().state, Unavailable);
    h.until_state(&id, Ready).await;
    let again = upstream().await.unwrap();
    assert_eq!(h.launches(), 4);
    (again.release)();
    h.done().await;
}
