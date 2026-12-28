//! Port of apps/daemon/src/boxes/remote/desktop/desktops.test.ts
//!
//! The VM desktop seam's box side against fakes: which boxes have a host, how installer refusals read, the in-box tmux's argv and listings, and watches
//! across a reconnect. The whole stack for real: vm_desktop_integration_test.rs.
use super::tmux::{BOX_DESKTOP_TMUX_SERVER, BoxDesktopTmux};
use super::*;
use crate::boxes::remote::gui::BoxBrowserRuntime;
use orq_api_5::api_pkg::BoxOs;
use orq_boxes_1::boxes::contracts::{BoxProcess, BoxProcessEvents};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_remote_1::boxes::remote::exec::testing::{FakeBoxes, box_record, fake_boxes};
use orq_config_3::config_pkg::StoredBox;
use orq_desktops_1::desktops::desktop_host::{DesktopAppEnvOptions, DesktopGroupOwner};
use orq_desktops_1::desktops::host_env::DesktopLayout;
use orq_desktops_1::desktops::manager::{DesktopTmux, NewServiceSessionOptions, NewServiceWindowOptions, ServiceWindow};
use rt::fs::{self, MkdirOptions, WriteFileOptions, sync};
use rt::process::{SpawnSyncOptions, spawn_sync};
use rt::stream::{PassThrough, Readable, Writable};
use rt::testing::temp_dir;
use rt::{Deferred, Regex, re};
use serde_json::json;

fn ready() -> DesktopHostStatus {
    DesktopHostStatus { available: true, tmux_usable: true, ..Default::default() }
}

type Ensure = Rc<dyn Fn(BoxGuiInstallOptions) -> Result<DesktopHostStatus>>;
struct FakeInstaller(Ensure);
#[async_trait(?Send)]
impl BoxGuiInstaller for FakeInstaller {
    async fn desktop_status(&self, _connection: Rc<dyn BoxConnection>, _options: BoxGuiStatusOptions) -> Result<DesktopHostStatus> {
        Ok(ready())
    }
    async fn ensure_desktop(&self, _connection: Rc<dyn BoxConnection>, options: BoxGuiInstallOptions) -> Result<DesktopHostStatus> {
        (self.0)(options)
    }
    async fn ensure_browser(&self, _connection: Rc<dyn BoxConnection>, _options: BoxGuiInstallOptions) -> Result<BoxBrowserRuntime> {
        Err(Error::new("not used here"))
    }
    fn forget(&self, _box_id: &str) {}
}

struct Harness {
    desktops: Rc<BoxDesktops>,
    connection: Rc<LocalBoxConnection>,
    boxes: FakeBoxes,
}
/// Box `b1`, connected, on `os`; `record`: how its record differs from a ready Linux box's, `None` for no record at all.
fn harness_with(record: Option<&dyn Fn(&mut StoredBox)>, os: BoxOs, ensure: Ensure) -> Harness {
    let connection = local_box_connection(LocalBoxConnectionOptions {
        box_id: Some("b1".into()),
        sys: BoxSysInfoOverrides { os: Some(os), ..Default::default() },
        ..Default::default()
    });
    let boxes = fake_boxes();
    if let Some(record) = record {
        boxes.add(box_record("b1", record), None);
    }
    boxes.set_connection("b1", Some(connection.clone()));
    let desktops = BoxDesktops::new(BoxDesktopsDeps::new(boxes.registry.clone(), boxes.hub.clone(), Rc::new(FakeInstaller(ensure))));
    Harness { desktops, connection, boxes }
}
fn harness() -> Harness {
    ensuring(|_| Ok(ready()))
}
fn ensuring(ensure: impl Fn(BoxGuiInstallOptions) -> Result<DesktopHostStatus> + 'static) -> Harness {
    harness_with(Some(&|_| {}), BoxOs::Linux, Rc::new(ensure))
}
fn quiet() -> Rc<dyn Fn(&str)> {
    Rc::new(|_| {})
}
fn desktop_error<T: std::fmt::Debug>(result: Result<T>) -> DesktopError {
    result.unwrap_err().downcast_ref::<DesktopError>().unwrap().clone()
}

/// only Linux boxes that are not on their way out have a desktop host, one per box
#[rt::test]
async fn only_live_linux_boxes_have_a_desktop_host() {
    let live = harness();
    let host = live.desktops.host("b1").unwrap();
    assert_eq!(host.box_id(), Some("b1"));
    assert!(live.desktops.host("other").is_none());
    let ok: Ensure = Rc::new(|_| Ok(ready()));
    assert!(harness_with(None, BoxOs::Linux, ok.clone()).desktops.host("b1").is_none());
    assert!(harness_with(Some(&|_| {}), BoxOs::Darwin, ok.clone()).desktops.host("b1").is_none());
    for state in ["destroying", "destroy-failed", "destroyed"] {
        let going = harness_with(Some(&|record| record.state = state.into()), BoxOs::Linux, ok.clone());
        assert!(going.desktops.host("b1").is_none(), "{state}");
    }
}

/// a box going away drops its host; listeners hear every change
#[rt::test]
async fn a_box_going_away_drops_its_host() {
    let h = harness();
    let heard: Rc<RefCell<Vec<String>>> = Rc::default();
    let hears = heard.clone();
    let off = h.desktops.on_change(Rc::new(move |box_id| hears.borrow_mut().push(box_id.to_owned())));
    assert!(h.desktops.host("b1").is_some());
    h.boxes.emit_connection("b1", false);
    h.boxes.update("b1", |record| record.state = "destroyed".into());
    assert_eq!(*heard.borrow(), ["b1", "b1"]);
    assert!(h.desktops.host("b1").is_none());
    off.off();
    h.boxes.emit_connection("b1", true);
    assert_eq!(heard.borrow().len(), 2);
}

/// installer refusals become 409 DESKTOP_UNAVAILABLE with their hint; other failures say what failed
#[rt::test]
async fn installer_refusals_become_409() {
    let refused = ensuring(|_| Err(BoxGuiUnavailableError::new("No sudo in this VM.").with_hint("Run the VM as root.").into()));
    let error = desktop_error(refused.desktops.ensure("b1", quiet()).await);
    assert_eq!(error.status, 409);
    assert_eq!(error.code, DESKTOP_UNAVAILABLE_CODE);
    assert_eq!(error.message, "No sudo in this VM.");
    assert_eq!(error.hint.as_deref(), Some("Run the VM as root."));
    let broken = ensuring(|_| Err(Error::new("apt-get exited 100")));
    let error = desktop_error(broken.desktops.ensure("b1", quiet()).await);
    assert_eq!((error.status, error.code.as_str()), (500, "DESKTOP_INSTALL_FAILED"));
    broken.connection.set_connected(false);
    let error = desktop_error(broken.desktops.ensure("b1", quiet()).await);
    assert_eq!((error.status, error.code.as_str()), (409, "DESKTOP_BOX_UNREACHABLE"));
    assert_eq!(desktop_error(broken.desktops.status("b1").await).code, "DESKTOP_BOX_UNREACHABLE");
    let windows = harness_with(Some(&|_| {}), BoxOs::Win32, Rc::new(|_| Ok(ready())));
    assert_eq!(desktop_error(windows.desktops.status("b1").await).code, DESKTOP_UNAVAILABLE_CODE);
}

/// progress lines reach the caller
#[rt::test]
async fn progress_lines_reach_the_caller() {
    let lines: Rc<RefCell<Vec<String>>> = Rc::default();
    let h = ensuring(|options| {
        options.on_progress.unwrap()("Unpacking openbox…");
        Ok(ready())
    });
    let told = lines.clone();
    assert_eq!(h.desktops.ensure("b1", Rc::new(move |line| told.borrow_mut().push(line.to_owned()))).await.unwrap(), ready());
    assert_eq!(*lines.borrow(), ["Unpacking openbox…"]);
}

/// a refusal is read off its code too (an installer error from elsewhere)
#[rt::test]
async fn a_refusal_is_read_off_its_code_too() {
    let h = ensuring(|_| Err(Error::new("Unsupported distro.").with_code("BOX_GUI_UNAVAILABLE").with_prop("hint", serde_json::Value::Null)));
    let error = desktop_error(h.desktops.ensure("b1", quiet()).await);
    assert_eq!((error.status, error.code.as_str(), error.message.as_str(), error.hint), (409, DESKTOP_UNAVAILABLE_CODE, "Unsupported distro.", None));
}

// tmux in the box

/// A box process that exits with a code, after writing its stdout and stderr.
struct ScriptedProcess {
    stdin: PassThrough,
    stdout: PassThrough,
    stderr: PassThrough,
    events: BoxProcessEvents,
}
impl BoxProcess for ScriptedProcess {
    fn stdin(&self) -> Writable {
        self.stdin.clone().into()
    }
    fn stdout(&self) -> Readable {
        self.stdout.clone().into()
    }
    fn stderr(&self) -> Readable {
        self.stderr.clone().into()
    }
    fn pid(&self) -> Option<i64> {
        Some(4242)
    }
    fn proc_id(&self) -> Option<&str> {
        None
    }
    fn exit_code(&self) -> Option<i64> {
        None
    }
    fn signal_code(&self) -> Option<String> {
        None
    }
    fn killed(&self) -> bool {
        false
    }
    fn kill(&self, _signal: Option<rt::process::Signal>) -> bool {
        false
    }
    fn resize(&self, _cols: i64, _rows: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

#[derive(Default)]
struct Answer {
    stdout: String,
    stderr: String,
    code: i64,
}
impl Answer {
    fn out(stdout: &str) -> Self {
        Self { stdout: stdout.into(), ..Default::default() }
    }
    fn failed(code: i64, stderr: &str) -> Self {
        Self { stderr: stderr.into(), code, ..Default::default() }
    }
}

type Calls = Rc<RefCell<Vec<Vec<String>>>>;
fn tmux_connection(answer: impl Fn(&[String]) -> Answer + 'static) -> (Rc<LocalBoxConnection>, Calls) {
    let calls: Calls = Rc::default();
    let connection = local_box_connection(LocalBoxConnectionOptions::default());
    let made = calls.clone();
    *connection.exec.borrow_mut() = Rc::new(move |options| {
        let args: Vec<String> = std::iter::once(options.command).chain(options.args).collect();
        made.borrow_mut().push(args.clone());
        let Answer { stdout, stderr, code } = answer(&args);
        let process =
            Rc::new(ScriptedProcess { stdin: PassThrough::new(), stdout: PassThrough::new(), stderr: PassThrough::new(), events: BoxProcessEvents::new() });
        let ending = process.clone();
        rt::time::set_timeout(0, move || {
            ending.stdout.end_with(stdout);
            ending.stderr.end_with(stderr);
            ending.events.emit_spawn();
            ending.events.emit_exit(Some(code), None);
        });
        Ok(process)
    });
    (connection, calls)
}
fn tmux_over(connection: &Rc<LocalBoxConnection>) -> Rc<BoxDesktopTmux> {
    let connection = connection.clone();
    BoxDesktopTmux::new(Rc::new(move || Ok(connection.clone())), None)
}
fn strings<const N: usize>(values: [&str; N]) -> Vec<String> {
    values.map(str::to_owned).into()
}
fn host_session() -> NewServiceSessionOptions {
    NewServiceSessionOptions {
        name: "orqsvc-desktop-a".into(),
        window_name: None,
        cwd: "/".into(),
        env: IndexMap::new(),
        bin: "/bin/sh".into(),
        args: vec![],
    }
}

/// in-box tmux: a private server, argv only, the host's listing rules
#[rt::test]
async fn in_box_tmux_is_a_private_server_with_the_hosts_listing_rules() {
    let (connection, calls) = tmux_connection(|args| {
        if args.iter().any(|arg| arg == "list-sessions") {
            return Answer::out("orqsvc-desktop-a\nother\norqsvc-desktop-b\n");
        }
        if args.iter().any(|arg| arg == "list-windows") {
            return Answer::out("123 host\n1 init-is-never-a-pane\n456 app-x y\ngarbled\n");
        }
        Answer::default()
    });
    let tmux = tmux_over(&connection);
    assert_eq!(tmux.list_service_sessions("orqsvc-desktop-").await.unwrap(), ["orqsvc-desktop-a", "orqsvc-desktop-b"]);
    assert_eq!(
        tmux.list_service_windows("orqsvc-desktop-a").await.unwrap(),
        [ServiceWindow { name: "host".into(), pane_pid: 123 }, ServiceWindow { name: "app-x y".into(), pane_pid: 456 }]
    );
    let session = NewServiceSessionOptions {
        window_name: Some("host".into()),
        cwd: "/d".into(),
        args: strings(["/s/desktop-host.sh", "/d"]),
        ..host_session()
    };
    tmux.new_service_session(session).await.unwrap();
    let window = NewServiceWindowOptions {
        session: "orqsvc-desktop-a".into(),
        name: "app-1".into(),
        cwd: "/d".into(),
        env: IndexMap::new(),
        bin: "/bin/sh".into(),
        args: strings(["/s/app-run.sh", "/d", "1"]),
    };
    tmux.new_service_window(window).await.unwrap();
    let calls = calls.borrow();
    for call in calls.iter() {
        assert_eq!(call[..3], ["tmux", "-L", BOX_DESKTOP_TMUX_SERVER]);
    }
    assert_eq!(
        calls[2][3..],
        ["new-session", "-d", "-s", "orqsvc-desktop-a", "-n", "host", "-c", "/d", "--", "/bin/sh", "/s/desktop-host.sh", "/d"]
    );
    assert_eq!(calls[3][3..6], ["new-window", "-d", "-t"]);
    assert_eq!(calls[3][6], "=orqsvc-desktop-a:");
    let error = tmux.list_service_sessions("orq-").await.unwrap_err();
    assert!(error.message().contains("service session name"), "{error}");
}

/// in-box tmux: no server is no sessions, a missing tmux too, but any other failure throws
#[rt::test]
async fn in_box_tmux_tells_no_server_from_other_failures() {
    let none = tmux_over(&tmux_connection(|_| Answer::failed(1, "no server running on /tmp/tmux-1000/x")).0);
    assert_eq!(none.list_service_sessions("orqsvc-desktop-").await.unwrap(), Vec::<String>::new());
    assert_eq!(none.list_service_windows("orqsvc-desktop-a").await.unwrap(), []);
    let missing = tmux_over(&tmux_connection(|_| Answer::failed(127, "")).0);
    assert_eq!(missing.list_service_sessions("orqsvc-desktop-").await.unwrap(), Vec::<String>::new());
    let broken = tmux_over(&tmux_connection(|_| Answer::failed(1, "server exited unexpectedly")).0);
    assert!(broken.list_service_sessions("orqsvc-desktop-").await.is_err());
    let error = broken.new_service_session(host_session()).await.unwrap_err();
    assert!(error.message().contains("server exited unexpectedly"), "{error}");
    // A kill of something gone is no error.
    broken.kill_service_session("orqsvc-desktop-a").await.unwrap();
    let down = local_box_connection(LocalBoxConnectionOptions::default());
    down.set_connected(false);
    assert!(tmux_over(&down).list_service_sessions("orqsvc-desktop-").await.is_err());
}

// The box host's files and watches

/// Box `b1`'s host over a connection, without any voxl.
fn host_over(connection: &Rc<LocalBoxConnection>) -> Rc<BoxDesktopHost> {
    BoxDesktopHost::new(options_over(connection))
}
fn options_over(connection: &Rc<LocalBoxConnection>) -> BoxDesktopHostOptions {
    let connection = connection.clone();
    BoxDesktopHostOptions::new("b1", Rc::new(move || Some(connection.clone())))
}
fn box_at(home: &str) -> Rc<LocalBoxConnection> {
    local_box_connection(LocalBoxConnectionOptions {
        sys: BoxSysInfoOverrides { home: Some(home.into()), ..Default::default() },
        ..Default::default()
    })
}

/// box host files: missing reads are null/empty, a tail is the end, a dir that is a symlink is refused
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn box_host_files() {
    let temp = temp_dir("orq-boxdesk-host-");
    let root = sync::realpath(temp.path()).unwrap();
    let at = |name: &str| format!("{root}/{name}");
    let connection = box_at(&root);
    let host = host_over(&connection);
    assert_eq!(host.desktop_dir("abc"), at(".orquester/desktops/abc"));
    assert_eq!(host.read_text(&at("nope")).await.unwrap(), None);
    assert_eq!(host.read_tail(&at("nope"), 10).await.unwrap(), "");
    assert_eq!(host.readdir(&at("nope")).await.unwrap(), Vec::<String>::new());
    fs::write_file(&at("log"), "0123456789").await.unwrap();
    assert_eq!(host.read_tail(&at("log"), 4).await.unwrap(), "6789");
    assert_eq!(host.read_text(&at("log")).await.unwrap().as_deref(), Some("0123456789"));
    assert!(host.exists(&at("log")).await.unwrap());

    let dirs = [at("a/b"), at("c")];
    host.prepare_dirs(&dirs).await.unwrap();
    for dir in &dirs {
        assert!(host.exists(dir).await.unwrap());
    }
    fs::mkdir(&at("elsewhere"), MkdirOptions::default()).await.unwrap();
    fs::symlink(&at("elsewhere"), &at("link")).await.unwrap();
    let error = host.prepare_dirs(&[at("link")]).await.unwrap_err();
    assert!(error.message().contains("not a directory owned by the VM's user"), "{error}");

    // The link down: every call refuses at once (and the manager reads that as "unknown", never "absent").
    connection.set_connected(false);
    assert!(!host.connected());
    assert!(host.read_text(&at("log")).await.is_err());
    assert!(host.exists(&at("log")).await.is_err());
}

/// Rust only: `desktop_dir` cannot fail, so a dropped link is refused by the call the manager makes next, before any record exists
#[rt::test]
async fn a_dropped_link_refuses_a_new_desktops_dir() {
    let connection = box_at("/home/me");
    let host = host_over(&connection);
    let dir = host.desktop_dir("abc");
    assert_eq!(host.socket_fallback(&dir, "abc").await.unwrap(), None);
    connection.set_connected(false);
    let error = host.socket_fallback(&dir, "abc").await.unwrap_err();
    assert_eq!((error.code(), error.message()), (Some("BOX_NOT_CONNECTED"), "The VM is not connected right now."));
}

/// box host watch: changes by name, a fresh watch after every reconnect, and unwatch on close
#[rt::test]
async fn box_host_watch() {
    let connection = local_box_connection(LocalBoxConnectionOptions::default());
    let host = host_over(&connection);
    let seen: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let next_change: Rc<RefCell<Option<Deferred<()>>>> = Rc::default();
    let (sees, next) = (seen.clone(), next_change.clone());
    let on_change = move |name: Option<&str>| {
        sees.borrow_mut().push(name.map(str::to_owned));
        let waiting = next.take();
        if let Some(waiting) = waiting {
            waiting.resolve(());
        }
    };
    let watch = host.watch("/d", Rc::new(on_change), Rc::new(|error| panic!("{error}"))).unwrap();
    let changed = || {
        let change = Deferred::new();
        next_change.replace(Some(change.clone()));
        change.promise()
    };
    let calls_of = |method: &str| -> Vec<serde_json::Value> {
        connection.calls.borrow().iter().filter(|call| call.method == method).map(|call| call.params.clone()).collect()
    };
    // In place: everything is checked once.
    changed().await;
    assert_eq!(*seen.borrow(), [None]);
    let params = calls_of("fs.watch").remove(0);
    let watch_id = params["watchId"].clone();
    assert!(watch_id.is_string());
    assert_eq!(params, json!({ "watchId": watch_id, "path": "/d", "recursive": false }));

    let changes = json!([{ "path": "/d/ready", "type": "create" }, { "path": "/d/x/y", "type": "update" }, { "path": "/d", "type": "update" }]);
    connection.emit_event("fs.change", &json!({ "watchId": watch_id, "changes": changes }));
    connection.emit_event("fs.change", &json!({ "watchId": "someone-else", "changes": [{ "path": "/d/host.exit", "type": "create" }] }));
    assert_eq!(*seen.borrow(), [None, Some("ready".into()), None]);

    connection.set_connected(false);
    let back = changed();
    connection.set_connected(true);
    back.await;
    assert_eq!(calls_of("fs.watch").len(), 2);
    assert_eq!(seen.borrow().last(), Some(&None));

    watch.close();
    assert!(calls_of("fs.unwatch").iter().any(|params| params["watchId"] == watch_id));
    connection.emit_event("fs.change", &json!({ "watchId": watch_id, "changes": [{ "path": "/d/ready", "type": "update" }] }));
    assert_eq!(seen.borrow().iter().filter(|name| name.as_deref() == Some("ready")).count(), 1);
}

/// box host env: the box's own base, never the host's (no host PATH or NODE_OPTIONS preload)
#[rt::test]
async fn box_host_env_is_the_boxs_own() {
    let connection =
        local_box_connection(LocalBoxConnectionOptions { sys: BoxSysInfoOverrides { cpus: Some(3), ..Default::default() }, ..Default::default() });
    let host = host_over(&connection);
    assert_eq!(host.parallelism(), 3);
    let layout = DesktopLayout {
        xauthority: "/x/Xauthority".into(),
        pulse_socket: "/x/pulse/native".into(),
        client_conf: "/x/client.conf".into(),
        bus: "/x/bus".into(),
        run_dir: "/x/run".into(),
        ..Default::default()
    };
    let user = [("FOO".to_owned(), "bar".to_owned())].into();
    let env = host.app_env(DesktopAppEnvOptions { layout, display: 7, render_threads: 2, user }).await.unwrap();
    let get = |key: &str| env.get(key).map(String::as_str);
    assert_eq!(get("DISPLAY"), Some(":7"));
    assert_eq!(get("XAUTHORITY"), Some("/x/Xauthority"));
    assert_eq!(get("FOO"), Some("bar"));
    assert_eq!(get("PATH"), None, "PATH stays the box's own (the tmux server's)");
    assert_eq!(get("NODE_OPTIONS"), None);
    assert_eq!(get("HOME"), None);
}

/// box host signals: a group is hit only while its leader still carries the desktop's marker
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn box_host_signals_only_the_desktops_own_group() {
    let signals: Rc<RefCell<Vec<String>>> = Rc::default();
    let sent = signals.clone();
    let (connection, _) = tmux_connection(move |call| {
        let [command, flag, script, args @ ..] = call else { panic!("{call:?}") };
        // Run the actual ownership check; replacing kill makes even a broken guard harmless.
        let script = format!("kill() {{ printf \"SIGNAL %s\\n\" \"$2\"; }}\n{script}");
        let args: Vec<&String> = [flag, &script].into_iter().chain(args).collect();
        let result = spawn_sync(command, &args, SpawnSyncOptions::default()).unwrap();
        let (stdout, stderr) = (String::from_utf8(result.stdout).unwrap(), String::from_utf8(result.stderr).unwrap());
        sent.borrow_mut().extend(stdout.split('\n').filter(|line| line.starts_with("SIGNAL ")).map(str::to_owned));
        Answer { stdout, stderr, code: result.status.unwrap_or(1) }
    });
    let host = host_over(&connection);
    let pid = i64::from(std::process::id());
    let executable = std::env::args().next().unwrap();
    let path = format!("PATH={}", rt::env::get("PATH").unwrap());
    let (term, kill) = (rt::process::SIGTERM, rt::process::SIGKILL);
    for (pgid, signal, owner) in [
        (pid, term, DesktopGroupOwner::Environ("XAUTHORITY=/d/other/Xauthority".into())),
        (pid, term, DesktopGroupOwner::Argument("/d/other".into())),
        (pid, kill, DesktopGroupOwner::Environ(path)),
        (pid, kill, DesktopGroupOwner::Argument(executable.clone())),
        (9_007_199_254_740_991, kill, DesktopGroupOwner::Argument(executable)),
    ] {
        host.signal_group(pgid, signal, Some(owner)).await.unwrap();
    }
    assert_eq!(*signals.borrow(), ["SIGNAL KILL", "SIGNAL KILL"], "only matching ownership markers allow a signal");
}

/// an orq-agent without unix channels is told apart, and its VM refuses desktops with how it updates
#[rt::test]
async fn an_agent_without_unix_channels_is_told_apart() {
    let h = harness();
    assert!(h.desktops.box_host("b1").unwrap().unix_channels().await.unwrap(), "a missing socket still means the channel kind exists");
    let old = harness();
    *old.connection.open_channel.borrow_mut() =
        Rc::new(|_| Box::pin(async { Err(Error::new("the box does not accept unix channels").with_code("UNKNOWN_CHANNEL")) }));
    let status = old.desktops.status("b1").await.unwrap();
    assert!(!status.available);
    assert!(status.warnings.first().is_some_and(|warning| warning.contains("orq-agent is too old for desktops")), "{status:?}");
    assert!(status.install_hint.as_ref().is_some_and(|hint| hint.contains("recreate the VM")), "{status:?}");
    let error = desktop_error(old.desktops.ensure("b1", quiet()).await);
    assert_eq!((error.status, error.code.as_str()), (409, DESKTOP_UNAVAILABLE_CODE));
    assert!(error.message.contains("updates itself once"), "{}", error.message);
}

/// box voxl: the host's binary is copied in once (status reads never copy), runs there, and survives the scripts' copy
#[rt::test]
async fn box_voxl_is_copied_in_once() {
    let temp = temp_dir("orq-boxdesk-voxl-");
    let root = sync::realpath(temp.path()).unwrap();
    let bin = format!("{root}/host-voxl");
    fs::write_file_with(&bin, "#!/bin/sh\necho 'voxl 0.3.4'\n", WriteFileOptions::new().mode(0o755)).await.unwrap();
    let home = format!("{root}/home");
    fs::mkdir(&home, MkdirOptions::default()).await.unwrap();
    let connection = box_at(&home);
    let host_voxl: ReadVoxlStatus = Rc::new(move || {
        let status = DesktopVoxlStatus { available: true, version: Some("0.3.4".into()), path: Some(bin.clone()), reason: None };
        Box::pin(async move { Ok(status) })
    });
    let host = BoxDesktopHost::new(BoxDesktopHostOptions { host_voxl: Some(host_voxl), ..options_over(&connection) });
    let probe_only = DesktopVoxlOptions { probe_only: true };
    let before = host.voxl(probe_only).await.unwrap();
    assert!(!before.available);
    assert!(before.reason.as_ref().is_some_and(|reason| reason.contains("copied into the VM")), "{before:?}");

    let copied = host.voxl(DesktopVoxlOptions::default()).await.unwrap();
    assert!(copied.available, "{copied:?}");
    assert_eq!(copied.version.as_deref(), Some("0.3.4"));
    let path = copied.path.clone().unwrap();
    let assets = format!("{home}/.orquester/desktop-assets");
    let copy: &Regex = re!(r"^voxl-[0-9a-f]{16}/voxl$");
    assert!(path.strip_prefix(&format!("{assets}/")).is_some_and(|path| copy.test(path)), "{path}");
    // The scripts' copy clears older script copies, never voxl's.
    host.scripts().await.unwrap();
    assert!(host.exists(&path).await.unwrap());
    assert_eq!(host.voxl(probe_only).await.unwrap(), copied);

    let without = host_over(&connection);
    assert!(!without.voxl(DesktopVoxlOptions::default()).await.unwrap().available);
    assert_eq!(fs::readdir(&assets).await.unwrap().iter().filter(|name| name.starts_with("voxl-")).count(), 1);
}
