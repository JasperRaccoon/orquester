//! Port of apps/daemon/src/boxes/remote/browser/box-browsers.test.ts
use super::*;
use crate::boxes::remote::exec::testing::{
    FakeAgentConnection, FakeAgentConnectionOptions, FakeBoxes, FakeProcBehavior, FakeProcControl, FakeProcHandlers, FakeProcStream, box_record,
    fake_agent_connection, fake_boxes,
};
use futures::FutureExt;
use orq_api_5::api_pkg::{BoxOs, BrowserNavAction, BrowserPickPayload, BrowserRunsIn, BrowserStateMessage, BrowserStatus};
use orq_boxes_client_1::boxes::testing::BoxSysInfoOverrides;
use orq_config_3::config_pkg::StoredBoxProject;
use orq_root_2::browsers::{BrowserManager, BrowserManagerOptions, BrowserSink, VM_DEVTOOLS_REFUSED};
use rt::LocalBoxFuture;
use serde_json::json;
use rt::path;
use rt::stream::Bytes;
use rt::testing::{TempDir, temp_dir};
use ws::{ServerOptions, WebSocketServer};

const PROJECT: &str = "/srv/workspaces/acme/app";
const MAC_PROJECT: &str = "/srv/workspaces/acme/mac";
const HOST_PROJECT: &str = "/srv/workspaces/acme/host-project";

fn hash() -> String {
    project_browser_hash(PROJECT)
}

type Ensure = Rc<dyn Fn(BoxEnsureBrowserOptions) -> LocalBoxFuture<'static, Result<BoxBrowserRuntime>>>;

/// An installer that is one function.
pub(super) struct FnInstaller(pub Ensure);
#[async_trait(?Send)]
impl BoxBrowserInstaller for FnInstaller {
    async fn ensure_browser(&self, _connection: Rc<dyn BoxConnection>, options: BoxEnsureBrowserOptions) -> Result<BoxBrowserRuntime> {
        (self.0)(options).await
    }
}

/// An installer that finds Chromium at `chromium_path`, after saying `line`.
pub(super) fn installed(chromium_path: &'static str, no_sandbox: bool, line: &'static str) -> Rc<dyn BoxBrowserInstaller> {
    Rc::new(FnInstaller(Rc::new(move |options| {
        if let Some(on_progress) = &options.on_progress {
            on_progress(line);
        }
        Box::pin(async move { Ok(BoxBrowserRuntime { chromium_path: chromium_path.into(), no_sandbox }) })
    })))
}

/// An installer that fails with `BOX_GUI_UNAVAILABLE`, and how often it was asked.
fn unavailable(message: &'static str, hint: Value) -> (Rc<dyn BoxBrowserInstaller>, Rc<Cell<usize>>) {
    let installs = Rc::new(Cell::new(0));
    let count = installs.clone();
    let ensure: Ensure = Rc::new(move |_| {
        count.set(count.get() + 1);
        let error = Error::new(message).with_code("BOX_GUI_UNAVAILABLE").with_prop("hint", hint.clone());
        Box::pin(async move { Err(error) })
    });
    (Rc::new(FnInstaller(ensure)), installs)
}

struct RigOptions {
    /// A scripted detached process; the second argument is the rig's connection (to drop its link mid-launch).
    behavior: Option<Rc<dyn Fn(&Rc<FakeProcControl>, &FakeAgentConnection) -> FakeProcHandlers>>,
    /// `None`: no installer wired.
    installer: Option<Rc<dyn BoxBrowserInstaller>>,
    launch_deadline_ms: i64,
    reconnect_deadline_ms: i64,
    exit_deadline_ms: i64,
}
impl Default for RigOptions {
    fn default() -> Self {
        Self {
            behavior: None,
            installer: Some(installed("/usr/bin/chromium", false, "apt-get install chromium")),
            launch_deadline_ms: 5_000,
            reconnect_deadline_ms: 50,
            exit_deadline_ms: 50,
        }
    }
}
impl RigOptions {
    fn behavior(mut self, behavior: impl Fn(&Rc<FakeProcControl>, &FakeAgentConnection) -> FakeProcHandlers + 'static) -> Self {
        self.behavior = Some(Rc::new(behavior));
        self
    }
}

struct Rig {
    dir: TempDir,
    connection: Rc<FakeAgentConnection>,
    boxes: FakeBoxes,
    vm: Rc<BoxBrowsers>,
    manager: Rc<BrowserManager>,
    warnings: Rc<RefCell<Vec<String>>>,
}
impl Rig {
    /// `t.after`.
    async fn done(self) {
        self.vm.stop().await;
    }
    fn error_message(&self, id: &str) -> String {
        self.manager.get(id).unwrap().error_message.unwrap_or_default()
    }
}

pub(super) fn project(name: &str, path: &str) -> Option<Option<StoredBoxProject>> {
    Some(Some(StoredBoxProject { workspace: "acme".into(), name: name.into(), path: path.into(), ..Default::default() }))
}

fn rig(options: RigOptions) -> Rig {
    let dir = temp_dir("orq-box-browsers-");
    // The behavior is given the connection it scripts, which exists only after it.
    let own: Rc<RefCell<std::rc::Weak<FakeAgentConnection>>> = Rc::default();
    let scripted = own.clone();
    let behavior = options.behavior.map(|script| -> FakeProcBehavior {
        Rc::new(move |control| {
            let connection = scripted.borrow().upgrade().unwrap();
            script(control, &connection)
        })
    });
    let connection = fake_agent_connection(FakeAgentConnectionOptions {
        box_id: Some("box-1".into()),
        sys: BoxSysInfoOverrides { data_dir: Some(dir.join("agent")), ..Default::default() },
        behavior,
        ..Default::default()
    });
    own.replace(Rc::downgrade(&connection));
    let mac = fake_agent_connection(FakeAgentConnectionOptions {
        box_id: Some("box-mac".into()),
        sys: BoxSysInfoOverrides { os: Some(BoxOs::Darwin), ..Default::default() },
        ..Default::default()
    });
    let boxes = fake_boxes();
    boxes.add(box_record("box-1", |record| record.project = project("app", PROJECT)), Some(connection.clone()));
    let mac_record = box_record("box-mac", |record| {
        record.kind = "macos".into();
        record.project = project("mac", MAC_PROJECT);
    });
    boxes.add(mac_record, Some(mac));
    let warnings: Rc<RefCell<Vec<String>>> = Rc::default();
    let warned = warnings.clone();
    let vm = BoxBrowsers::new(BoxBrowsersDeps {
        installer: options.installer,
        logger: Some(Rc::new(move |message, _| warned.borrow_mut().push(message.to_owned()))),
        launch_deadline_ms: Some(options.launch_deadline_ms),
        reconnect_deadline_ms: Some(options.reconnect_deadline_ms),
        exit_deadline_ms: Some(options.exit_deadline_ms),
        ..BoxBrowsersDeps::new(boxes.registry.clone(), boxes.hub.clone())
    });
    let manager = manager(&vm, dir.join("browsers.json"), dir.join("profiles"));
    Rig { dir, connection, boxes, vm, manager, warnings }
}

/// A manager without a host Chromium.
pub(super) fn manager(vm: &Rc<BoxBrowsers>, index_file: String, profiles_dir: String) -> Rc<BrowserManager> {
    let vm = vm.clone();
    BrowserManager::new(BrowserManagerOptions {
        index_file,
        profiles_dir,
        resolve_chromium: Rc::new(|| None),
        remote_chrome: Some(Rc::new(move |project_path| vm.launcher_for(project_path))),
    })
}

/// A sink that keeps the first state it is told.
#[derive(Default)]
struct StateSink(RefCell<Option<BrowserStateMessage>>);
impl BrowserSink for StateSink {
    fn on_frame(&self, _jpeg: &Bytes) {}
    fn on_state(&self, state: &BrowserStateMessage) {
        self.0.borrow_mut().get_or_insert_with(|| state.clone());
    }
    fn on_picked(&self, _payload: &BrowserPickPayload) {}
    fn on_end(&self) {}
}

/// Subscribe and answer the first state the tab reports (an error, in these tests).
async fn first_state(manager: &Rc<BrowserManager>, id: &str) -> BrowserStateMessage {
    let sink = Rc::new(StateSink::default());
    manager.subscribe(id, sink.clone()).await.unwrap().off();
    let state = sink.0.borrow().clone();
    state.expect("the tab reported a state")
}

fn is_chrome(spec: &BoxExecOptions) -> bool {
    spec.detach.as_ref().is_some_and(|detach| detach.proc_id.starts_with(BOX_BROWSER_PROC_PREFIX))
}

fn chrome_execs(connection: &FakeAgentConnection) -> Vec<BoxExecOptions> {
    connection.execs.borrow().iter().filter(|spec| is_chrome(spec)).cloned().collect()
}

fn proc_id_of(spec: &BoxExecOptions) -> &str {
    &spec.detach.as_ref().unwrap().proc_id
}

fn detached(command: &str, proc_id: String) -> BoxExecOptions {
    BoxExecOptions { command: command.into(), detach: Some(BoxDetachSpec { proc_id, buffer_bytes: None }), ..Default::default() }
}

#[track_caller]
fn assert_conflict<T: std::fmt::Debug>(result: Result<T>) {
    let error = result.unwrap_err();
    assert_eq!(error.downcast_ref::<BrowserError>().map(|error| error.status_code), Some(409), "{error}");
}

fn has(spec: &BoxExecOptions, arg: &str) -> bool {
    spec.args.iter().any(|given| given == arg)
}

/// only a Linux box project's tab runs in the box; it needs no host Chromium, the others still do
#[rt::test]
async fn only_a_linux_box_projects_tab_runs_in_the_box() {
    let r = rig(RigOptions::default());
    assert!(r.vm.runs_in_box(PROJECT));
    assert!(r.vm.runs_in_box(&format!("{PROJECT}/sub")));
    assert!(!r.vm.runs_in_box(MAC_PROJECT));
    assert!(!r.vm.runs_in_box(HOST_PROJECT));
    assert!(r.vm.launcher_for(MAC_PROJECT).is_none());
    r.boxes.update("box-1", |record| record.kind = "linux-gpu".into());
    assert!(r.vm.runs_in_box(PROJECT));
    r.boxes.update("box-1", |record| record.kind = "windows".into());
    assert!(!r.vm.runs_in_box(PROJECT));
    r.boxes.update("box-1", |record| record.kind = "linux".into());

    let tab = r.manager.create(PROJECT, Some("http://localhost:5173")).await.unwrap();
    assert_eq!(tab.runs_in, Some(BrowserRunsIn::Box));
    assert_eq!(tab.status, BrowserStatus::Stopped);
    assert_conflict(r.manager.create(MAC_PROJECT, None).await);
    assert_conflict(r.manager.create(HOST_PROJECT, None).await);
    assert_eq!(r.connection.execs.borrow().len(), 0, "creating a tab starts nothing");
    r.done().await;
}

/// an installer that cannot install shows its reason and hint on the tab
#[rt::test]
async fn an_installer_that_cannot_install_shows_its_reason_and_hint() {
    let (installer, _) = unavailable("No package manager found in the VM.", "Use an Ubuntu or Debian image.".into());
    let r = rig(RigOptions { installer: Some(installer), ..Default::default() });
    let updates: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = updates.clone();
    r.manager.lifecycle.updated.on(move |summary| {
        seen.borrow_mut().push(format!("{}:{}", summary.status.as_str(), summary.progress.as_deref().unwrap_or_default()));
    });
    let tab = r.manager.create(PROJECT, None).await.unwrap();
    let state = first_state(&r.manager, &tab.id).await;
    assert_eq!(state.status, BrowserStatus::Error);
    let summary = r.manager.get(&tab.id).unwrap();
    assert_eq!(
        summary.error_message.as_deref(),
        Some("Chromium is not available in the VM: No package manager found in the VM. Use an Ubuntu or Debian image.")
    );
    assert_eq!(summary.progress, None);
    assert!(updates.borrow().iter().any(|update| update == "starting:Preparing Chromium in the VM…"), "the starting step is published");
    assert_eq!(chrome_execs(&r.connection).len(), 0);
    r.done().await;
}

/// a box that is away fails the launch with a clear message; Relaunch after it is back retries
#[rt::test]
async fn a_box_that_is_away_fails_the_launch_and_relaunch_retries() {
    let (installer, installs) = unavailable("not wired", Value::Null);
    let r = rig(RigOptions { installer: Some(installer), ..Default::default() });
    let tab = r.manager.create(PROJECT, None).await.unwrap();
    r.connection.drop_link();
    first_state(&r.manager, &tab.id).await;
    assert!(r.error_message(&tab.id).contains("VM is not connected"));
    assert_eq!(installs.get(), 0);
    r.connection.restore_link();
    let _ = r.manager.navigate(&tab.id, BrowserNavAction::Reload, None).await;
    assert_eq!(installs.get(), 1, "the Relaunch tried again");
    assert_eq!(r.manager.get(&tab.id).unwrap().status, BrowserStatus::Error, "a failed Relaunch is not left starting");
    assert_eq!(r.error_message(&tab.id), "Chromium is not available in the VM: not wired.");
    r.done().await;
}

/// a tab that subscribes while its box is away (a daemon that just started) launches once the box is back
#[rt::test]
async fn a_tab_that_subscribes_while_its_box_is_away_launches_once_it_is_back() {
    let (installer, installs) = unavailable("not wired", Value::Null);
    let r = rig(RigOptions { installer: Some(installer), reconnect_deadline_ms: 10_000, ..Default::default() });
    let tab = r.manager.create(PROJECT, None).await.unwrap();
    r.connection.drop_link();
    let waiting = Deferred::new();
    let waits = waiting.clone();
    r.manager.lifecycle.updated.on(move |summary| {
        if summary.progress.as_deref() == Some("Waiting for the VM to connect…") {
            waits.resolve(());
        }
    });
    let (manager, id) = (r.manager.clone(), tab.id.clone());
    let state = rt::spawn(async move { first_state(&manager, &id).await });
    waiting.promise().await;
    assert_eq!(installs.get(), 0, "nothing runs while the box is away");
    r.connection.restore_link();
    state.await;
    assert_eq!(installs.get(), 1, "the launch went on once the box was back");
    assert_eq!(r.error_message(&tab.id), "Chromium is not available in the VM: not wired.");
    r.done().await;
}

/// a launch waiting for its box ends at once when the box is destroyed
#[rt::test]
async fn a_launch_waiting_for_its_box_ends_when_the_box_is_destroyed() {
    let r = rig(RigOptions { reconnect_deadline_ms: 10_000, ..Default::default() });
    let tab = r.manager.create(PROJECT, None).await.unwrap();
    r.connection.drop_link();
    let (manager, id) = (r.manager.clone(), tab.id.clone());
    let state = rt::spawn(async move { first_state(&manager, &id).await });
    r.boxes.update("box-1", |record| record.state = "destroyed".into());
    assert_eq!(state.await.status, BrowserStatus::Error);
    assert!(r.error_message(&tab.id).contains("VM was destroyed"));
    r.done().await;
}

/// a launch stops the project's leftover Chromium first, in its own profile dir under the agent's data dir
#[rt::test]
async fn a_launch_stops_the_projects_leftover_chromium_first() {
    let r = rig(RigOptions::default().behavior(|control, _| {
        let id = proc_id_of(&control.spec);
        if !id.ends_with("-leftover") && id != "other-job" {
            control.write("[ERROR:ozone_platform_x11.cc] boom: missing libnss3.so\n", FakeProcStream::Stderr);
            control.exit(Some(127), None);
        }
        FakeProcHandlers::default() // runs until signalled
    }));
    // What a crashed daemon left behind: this project's Chromium, another project's, an unrelated job.
    let leftover = format!("{BOX_BROWSER_PROC_PREFIX}{}-leftover", hash());
    let others = format!("{BOX_BROWSER_PROC_PREFIX}ffffffffffffffff-leftover");
    let _first = r.connection.exec(detached("/usr/bin/chromium", leftover.clone())).unwrap();
    let _second = r.connection.exec(detached("/usr/bin/chromium", others.clone())).unwrap();
    let _third = r.connection.exec(detached("sleep", "other-job".into())).unwrap();

    let tab = r.manager.create(PROJECT, None).await.unwrap();
    first_state(&r.manager, &tab.id).await;
    let message = r.error_message(&tab.id);
    let expected = "exited (code 127) before it was ready: [ERROR:ozone_platform_x11.cc] boom: missing libnss3.so";
    assert!(message.contains(expected), "{message}");

    assert!(r.connection.proc(&leftover).is_none(), "the leftover was killed and released");
    assert!(r.connection.proc(&others).is_some(), "another project's Chromium is not this launch's");
    assert!(r.connection.proc("other-job").is_some());
    let signals: Vec<Value> = r.connection.calls.borrow().iter().filter(|call| call.method == "proc.signal").map(|call| call.params.clone()).collect();
    assert_eq!(signals, [json!({ "procId": leftover, "signal": "SIGKILL" })]);

    let execs = chrome_execs(&r.connection).split_off(2);
    let [spec] = &execs[..] else { panic!("a failure that is not the sandbox's is not retried") };
    let profile_dir = path::join(&[r.dir.path(), "agent", "browser-profiles", &hash()]);
    assert!(has(spec, &format!("--user-data-dir={profile_dir}")));
    assert!(rt::fs::stat(&profile_dir).await.unwrap().is_directory());
    assert!(r.connection.proc(proc_id_of(spec)).is_none(), "the failed start was released");
    assert_eq!(r.vm.list(), []);
    r.done().await;
}

/// a sandbox failure is retried once unsandboxed; a box that cannot sandbox starts unsandboxed
#[rt::test]
async fn a_sandbox_failure_is_retried_once_unsandboxed() {
    let r = rig(RigOptions::default().behavior(|control, _| {
        let line = "[FATAL:zygote_host_impl_linux.cc(127)] No usable sandbox! Update your kernel or see …\n";
        control.write(line, FakeProcStream::Stderr);
        control.exit(None, Some("SIGTRAP"));
        FakeProcHandlers::default()
    }));
    let tab = r.manager.create(PROJECT, None).await.unwrap();
    first_state(&r.manager, &tab.id).await;
    let execs = chrome_execs(&r.connection);
    assert_eq!(execs.len(), 2);
    assert!(!has(&execs[0], "--no-sandbox"));
    assert!(has(&execs[1], "--no-sandbox"));
    assert!(r.error_message(&tab.id).contains("SIGTRAP"));
    r.done().await;

    let root = rig(RigOptions { installer: Some(installed("/opt/chromium/chrome", true, "")), ..Default::default() }.behavior(|control, _| {
        control.write("No usable sandbox!\n", FakeProcStream::Stderr);
        control.exit(Some(1), None);
        FakeProcHandlers::default()
    }));
    let root_tab = root.manager.create(PROJECT, None).await.unwrap();
    first_state(&root.manager, &root_tab.id).await;
    let root_execs = chrome_execs(&root.connection);
    assert_eq!(root_execs.len(), 1, "already unsandboxed: nothing to retry");
    assert_eq!(root_execs[0].command, "/opt/chromium/chrome");
    assert!(has(&root_execs[0], "--no-sandbox"));
    root.done().await;
}

/// a Chromium that never announces its endpoint fails at the deadline and is killed
#[rt::test]
async fn a_chromium_that_never_announces_its_endpoint_fails_at_the_deadline() {
    let r = rig(RigOptions { launch_deadline_ms: 40, ..Default::default() });
    let tab = r.manager.create(PROJECT, None).await.unwrap();
    first_state(&r.manager, &tab.id).await;
    assert!(r.error_message(&tab.id).contains("did not expose a debugging endpoint within 1 s"));
    let execs = chrome_execs(&r.connection);
    assert!(r.connection.proc(proc_id_of(&execs[0])).is_none(), "killed and released");
    assert!(r.connection.calls.borrow().iter().any(|call| call.method == "proc.signal" && call.params["signal"] == "SIGKILL"));
    r.done().await;
}

/// a box that (re)connects has the Chromiums this daemon does not own stopped
#[rt::test(paused)]
async fn a_box_that_reconnects_has_the_leftover_chromiums_stopped() {
    let r = rig(RigOptions::default());
    let own = format!("{BOX_BROWSER_PROC_PREFIX}{}-a", hash());
    let other = format!("{BOX_BROWSER_PROC_PREFIX}0123456789abcdef-b");
    let _first = r.connection.exec(detached("/usr/bin/chromium", own.clone())).unwrap();
    let _second = r.connection.exec(detached("/usr/bin/chromium", other.clone())).unwrap();
    let _third = r.connection.exec(detached("sleep", "agent-claude-1".into())).unwrap();
    r.connection.drop_link();
    r.connection.restore_link(); // the hub announces the link back
    let swept = async {
        while r.connection.proc(&own).is_some() || r.connection.proc(&other).is_some() {
            r.connection.next_call("proc.release").await;
        }
    };
    rt::time::timeout(60_000, swept).await.expect("the leftovers are killed and released");
    assert!(r.connection.proc("agent-claude-1").is_some(), "other detached processes are left alone");
    assert_eq!(*r.warnings.borrow(), Vec::<String>::new());
    r.done().await;
}

/// without an installer no tab runs in a box: box projects keep today's host Chromium path
#[rt::test]
async fn without_an_installer_no_tab_runs_in_a_box() {
    let r = rig(RigOptions { installer: None, ..Default::default() });
    assert!(!r.vm.runs_in_box(PROJECT));
    assert!(r.vm.launcher_for(PROJECT).is_none());
    // No host Chromium here either: the create is refused as for any host-browser project.
    assert_conflict(r.manager.create(PROJECT, None).await);
    r.done().await;
}

/// a VM tab never gets DevTools on the daemon's origin
#[rt::test]
async fn a_vm_tab_never_gets_devtools_on_the_daemons_origin() {
    let r = rig(RigOptions::default());
    let tab = r.manager.create(PROJECT, None).await.unwrap();
    let port = r.manager.devtools_port(&tab.id).await;
    assert_eq!(port.as_ref().unwrap_err().message(), VM_DEVTOOLS_REFUSED);
    assert_conflict(port);
    let endpoint = r.manager.devtools_endpoint(&tab.id).await;
    assert_eq!(endpoint.as_ref().unwrap_err().message(), VM_DEVTOOLS_REFUSED);
    assert_conflict(endpoint);
    assert_eq!(r.connection.execs.borrow().len(), 0, "and asking starts nothing");
    r.done().await;
}

/// a sandbox-looking failure is retried only once the first Chromium is known to have ended
#[rt::test]
async fn a_sandbox_failure_is_retried_only_once_the_first_chromium_has_ended() {
    // It cannot be killed: a second Chromium beside it would fight it for the profile.
    let stuck = rig(RigOptions { launch_deadline_ms: 40, ..Default::default() }.behavior(|control, _| {
        control.write("No usable sandbox!\n", FakeProcStream::Stderr);
        FakeProcHandlers { on_signal: Some(Rc::new(|_| {})), ..Default::default() }
    }));
    let tab = stuck.manager.create(PROJECT, None).await.unwrap();
    first_state(&stuck.manager, &tab.id).await;
    assert_eq!(chrome_execs(&stuck.connection).len(), 1, "no retry beside a live first process");
    assert!(stuck.error_message(&tab.id).contains("No usable sandbox"));
    stuck.done().await;

    // Killed at the deadline: ended, so the unsandboxed retry runs.
    let killed = rig(RigOptions { launch_deadline_ms: 40, ..Default::default() }.behavior(|control, _| {
        control.write("No usable sandbox!\n", FakeProcStream::Stderr);
        FakeProcHandlers::default()
    }));
    let killed_tab = killed.manager.create(PROJECT, None).await.unwrap();
    first_state(&killed.manager, &killed_tab.id).await;
    let execs = chrome_execs(&killed.connection);
    assert_eq!(execs.len(), 2);
    assert!(has(&execs[1], "--no-sandbox"));
    killed.done().await;
}

/// a link that drops mid-start is not retried, and the detached process is stopped by id once the link is back
#[rt::test]
async fn a_link_that_drops_mid_start_is_not_retried() {
    // A long exit deadline: a detached process must not be waited on at all.
    let r = rig(RigOptions { exit_deadline_ms: 60_000, ..Default::default() }.behavior(|control, connection| {
        control.write("No usable sandbox!\n", FakeProcStream::Stderr);
        connection.drop_link();
        connection.restore_link();
        FakeProcHandlers::default()
    }));
    let tab = r.manager.create(PROJECT, None).await.unwrap();
    first_state(&r.manager, &tab.id).await;
    assert!(r.error_message(&tab.id).contains("connection to the VM dropped while Chromium was starting"));
    let execs = chrome_execs(&r.connection);
    assert_eq!(execs.len(), 1, "a dropped link is not a sandbox failure");
    assert!(r.connection.proc(proc_id_of(&execs[0])).is_none(), "stopped through an attach and released");
    r.done().await;
}

/// closing the last tab cancels a launch still installing Chromium, at once
#[rt::test]
async fn closing_the_last_tab_cancels_a_launch_still_installing() {
    let seen: Rc<RefCell<Option<AbortSignal>>> = Rc::default();
    let installing = Deferred::new();
    let (told, entered) = (seen.clone(), installing.clone());
    let ensure: Ensure = Rc::new(move |options| {
        told.replace(options.signal);
        entered.resolve(());
        futures::future::pending().boxed_local() // an install that never finishes on its own
    });
    let r = rig(RigOptions { installer: Some(Rc::new(FnInstaller(ensure))), ..Default::default() });
    let tab = r.manager.create(PROJECT, None).await.unwrap();
    let (manager, id) = (r.manager.clone(), tab.id.clone());
    let subscribed = rt::spawn(async move { manager.subscribe(&id, Rc::new(StateSink::default())).await });
    installing.promise().await;
    r.manager.close(&tab.id).await.unwrap();
    assert!(seen.borrow().as_ref().unwrap().aborted(), "the installer was told to stop");
    subscribed.await.unwrap().off();
    assert_eq!(chrome_execs(&r.connection).len(), 0, "no Chromium was started");
    assert_eq!(r.manager.list(None), []);
    r.done().await;
}

/// closing the last tab while Chromium starts ends that Chromium before the close returns
#[rt::test(paused)]
async fn closing_the_last_tab_while_chromium_starts_ends_it() {
    let r = rig(RigOptions { exit_deadline_ms: 60_000, ..Default::default() }); // never announces its endpoint
    let tab = r.manager.create(PROJECT, None).await.unwrap();
    let started = r.connection.next_exec(is_chrome);
    let (manager, id) = (r.manager.clone(), tab.id.clone());
    let subscribed = rt::spawn(async move { manager.subscribe(&id, Rc::new(StateSink::default())).await });
    let spec = started.await;
    // Nothing asked that Chromium to exit: the close does not wait for its exit, which only the deadline would end.
    rt::time::timeout(30_000, r.manager.close(&tab.id)).await.expect("closed before the exit deadline").unwrap();
    assert!(r.connection.proc(proc_id_of(&spec)).is_none(), "killed and released");
    subscribed.await.unwrap().off();
    assert_eq!(r.vm.list(), []);
    r.done().await;
}

/// a shutdown waits for the end of a Chromium that is still starting
#[rt::test]
async fn a_shutdown_waits_for_the_end_of_a_starting_chromium() {
    let r = rig(RigOptions::default().behavior(|control, _| {
        let control = control.clone();
        let on_signal = move |_: &str| {
            let control = control.clone();
            rt::time::set_timeout(1, move || control.exit(None, Some("SIGKILL")));
        };
        FakeProcHandlers { on_signal: Some(Rc::new(on_signal)), ..Default::default() }
    }));
    let tab = r.manager.create(PROJECT, None).await.unwrap();
    let started = r.connection.next_exec(is_chrome);
    let (manager, id) = (r.manager.clone(), tab.id.clone());
    let state = rt::spawn(async move { first_state(&manager, &id).await });
    let spec = started.await;
    r.vm.stop().await;
    assert!(r.connection.proc(proc_id_of(&spec)).is_none(), "killed and released while the link is still up");
    state.await;
}

/// the CDP socket to a box closes on a message over the cap
#[rt::test]
async fn the_cdp_socket_closes_on_a_message_over_the_cap() {
    let server = WebSocketServer::new(ServerOptions { port: Some(0), host: Some("127.0.0.1".into()), ..Default::default() }).unwrap();
    server.listening().await.unwrap();
    server.on_connection(|socket, _| {
        let to = socket.clone();
        socket.on_message(move |_, _| to.send("x".repeat(2048)).unwrap());
    });
    let transport = connect_bounded_transport(&format!("ws://127.0.0.1:{}/devtools/browser/x", server.port()), 1024).await.unwrap();
    let closed = Deferred::new();
    let closes = closed.clone();
    transport.set_onclose(Some(Rc::new(move || _ = closes.resolve(()))));
    let delivered = Rc::new(Cell::new(false));
    let got = delivered.clone();
    transport.set_onmessage(Some(Rc::new(move |_| got.set(true))));
    transport.send("{}").unwrap();
    closed.promise().await;
    assert!(!delivered.get(), "an oversized message is never delivered");
    server.close().detach();
}
