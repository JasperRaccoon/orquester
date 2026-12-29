//! Port of apps/daemon/src/boxes/remote/browser/box-browsers.integration.test.ts
//!
//! The VM browser end to end with a real Chromium: the "box" is this machine (`local_box_connection`), the installer hands back the
//! local Chrome, and the forward is the double's real loopback listener. Skipped without Chrome.
//!
//! The double runs processes but keeps no table of detached ones, so [`detached_local_box`] adds `orq-agent`'s: `proc.list`,
//! `proc.signal`, `proc.release` and a watching `attach` over the real child processes.
use super::box_browsers_test::{installed, manager, project};
use super::*;
use crate::boxes::remote::exec::testing::{box_record, fake_boxes};
use orq_api_5::api_pkg::{BrowserNavAction, BrowserPickPayload, BrowserRunsIn, BrowserStateMessage, BrowserStatus, BrowserSummary};
use orq_boxes_1::boxes::contracts::BoxProcessEvents;
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_root_2::browsers::{BrowserManager, BrowserSink, VM_DEVTOOLS_REFUSED};
use rt::json::to_value;
use rt::process::Signal;
use rt::stream::{Bytes, PassThrough, Readable, Writable};
use rt::testing::{TempDir, temp_dir};

const CHROME: &str = "/usr/bin/google-chrome";
const PROJECT: &str = "/srv/workspaces/acme/vm-app";

/// True (and said) where these tests cannot run.
fn skip() -> bool {
    let missing = !rt::fs::sync::exists(CHROME);
    if missing {
        eprintln!("skipped: {CHROME} is not installed");
    }
    missing
}

fn set_immediate(f: impl FnOnce() + 'static) {
    rt::spawn(async move {
        rt::promise::after_microtasks(12).await;
        f();
    })
    .detach();
}

struct Detached {
    proc: Rc<dyn BoxProcess>,
    exited: Cell<bool>,
}

struct Forwarded {
    forward: Rc<dyn BoxHostForward>,
    closed: Cell<bool>,
}
#[async_trait(?Send)]
impl BoxHostForward for Forwarded {
    fn host_port(&self) -> u16 {
        self.forward.host_port()
    }
    fn box_port(&self) -> u16 {
        self.forward.box_port()
    }
    async fn close(&self) -> Result<()> {
        self.closed.set(true);
        self.forward.close().await
    }
}

#[derive(Default)]
struct DetachedState {
    detached: RefCell<IndexMap<String, Rc<Detached>>>,
    forwards: RefCell<Vec<Rc<Forwarded>>>,
    /// Chromium execs, with what the test made each one do.
    chrome_execs: RefCell<Vec<BoxExecOptions>>,
    /// The next Chromium execs answered by a fake that fails like a missing sandbox.
    sandbox_failures: Cell<usize>,
}
impl DetachedState {
    fn entry(&self, proc_id: &str) -> Option<Rc<Detached>> {
        self.detached.borrow().get(proc_id).cloned()
    }
    fn track(&self, proc_id: String, proc: Rc<dyn BoxProcess>) -> Rc<dyn BoxProcess> {
        let entry = Rc::new(Detached { proc: proc.clone(), exited: Cell::new(false) });
        let exits = entry.clone();
        proc.once_exit(move |_, _| exits.exited.set(true));
        self.detached.borrow_mut().insert(proc_id, entry);
        proc
    }
    fn all_closed(&self) -> bool {
        self.forwards.borrow().iter().all(|forward| forward.closed.get())
    }
}

/// A viewer of a process that is another handle's.
struct WatchingProcess {
    target: Rc<Detached>,
    streams: [PassThrough; 3],
    events: BoxProcessEvents,
}
impl WatchingProcess {
    fn new(target: Rc<Detached>) -> Self {
        let events = BoxProcessEvents::new();
        let to = events.clone();
        if target.exited.get() {
            let target = target.clone();
            set_immediate(move || to.emit_exit(target.proc.exit_code(), target.proc.signal_code().as_deref()));
        } else {
            target.proc.once_exit(move |code, signal| to.emit_exit(code, signal));
        }
        Self { target, streams: std::array::from_fn(|_| PassThrough::new()), events }
    }
}
impl BoxProcess for WatchingProcess {
    fn stdin(&self) -> Writable {
        self.streams[0].clone().into()
    }
    fn stdout(&self) -> Readable {
        self.streams[1].clone().into()
    }
    fn stderr(&self) -> Readable {
        self.streams[2].clone().into()
    }
    fn pid(&self) -> Option<i64> {
        self.target.proc.pid()
    }
    fn proc_id(&self) -> Option<&str> {
        self.target.proc.proc_id()
    }
    fn exit_code(&self) -> Option<i64> {
        self.target.proc.exit_code()
    }
    fn signal_code(&self) -> Option<String> {
        self.target.proc.signal_code()
    }
    fn killed(&self) -> bool {
        self.target.proc.killed()
    }
    fn kill(&self, signal: Option<Signal>) -> bool {
        self.target.proc.kill(signal)
    }
    fn resize(&self, _cols: i64, _rows: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

/// A process that writes Chromium's sandbox failure and exits, like a box without user namespaces.
struct SandboxFailure {
    proc_id: String,
    streams: [PassThrough; 3],
    exit_code: Rc<Cell<Option<i64>>>,
    events: BoxProcessEvents,
}
impl SandboxFailure {
    fn new(proc_id: &str) -> Self {
        let streams: [PassThrough; 3] = std::array::from_fn(|_| PassThrough::new());
        let (exit_code, events) = (Rc::new(Cell::new(None)), BoxProcessEvents::new());
        let (own, code, to) = (streams.clone(), exit_code.clone(), events.clone());
        set_immediate(move || {
            own[2].end_with("[FATAL:zygote_host_impl_linux.cc(128)] No usable sandbox! Update your kernel.\n");
            own[1].end();
            code.set(Some(1));
            to.emit_exit(Some(1), None);
        });
        Self { proc_id: proc_id.to_owned(), streams, exit_code, events }
    }
}
impl BoxProcess for SandboxFailure {
    fn stdin(&self) -> Writable {
        self.streams[0].clone().into()
    }
    fn stdout(&self) -> Readable {
        self.streams[1].clone().into()
    }
    fn stderr(&self) -> Readable {
        self.streams[2].clone().into()
    }
    fn pid(&self) -> Option<i64> {
        None
    }
    fn proc_id(&self) -> Option<&str> {
        Some(&self.proc_id)
    }
    fn exit_code(&self) -> Option<i64> {
        self.exit_code.get()
    }
    fn signal_code(&self) -> Option<String> {
        None
    }
    fn killed(&self) -> bool {
        false
    }
    fn kill(&self, _signal: Option<Signal>) -> bool {
        false
    }
    fn resize(&self, _cols: i64, _rows: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

fn detached_local_box(data_dir: String) -> (Rc<LocalBoxConnection>, Rc<DetachedState>) {
    let base = local_box_connection(LocalBoxConnectionOptions {
        box_id: Some("box-vm".into()),
        sys: BoxSysInfoOverrides { data_dir: Some(data_dir), ..Default::default() },
        ..Default::default()
    });
    let state = Rc::new(DetachedState::default());
    let link = Rc::downgrade(&base);
    let require_connected: Rc<dyn Fn() -> Result<()>> = Rc::new(move || {
        if link.upgrade().is_some_and(|link| link.connected()) { Ok(()) } else { Err(Error::new("Box is not connected").with_code("BOX_NOT_CONNECTED")) }
    });

    let exec = base.exec.borrow().clone();
    let (this, connected) = (state.clone(), require_connected.clone());
    base.exec.replace(Rc::new(move |spec| {
        let Some(detach) = spec.detach.clone() else { return exec(spec) };
        let is_chrome = spec.command == CHROME;
        if is_chrome {
            this.chrome_execs.borrow_mut().push(spec.clone());
        }
        if is_chrome && this.sandbox_failures.get() > 0 {
            connected()?;
            this.sandbox_failures.set(this.sandbox_failures.get() - 1);
            let fake = Rc::new(SandboxFailure::new(&detach.proc_id));
            return Ok(this.track(detach.proc_id, fake));
        }
        let proc = exec(spec)?;
        Ok(this.track(detach.proc_id, proc))
    }));

    let (this, connected) = (state.clone(), require_connected.clone());
    base.attach.replace(Rc::new(move |proc_id, _| {
        connected()?;
        match this.entry(&proc_id) {
            Some(entry) => Ok(Rc::new(WatchingProcess::new(entry))),
            None => Err(Error::new(format!("UNKNOWN_PROC {proc_id}")).with_code("UNKNOWN_PROC")),
        }
    }));

    let forward_to_host = base.forward_to_host.borrow().clone();
    let this = state.clone();
    base.forward_to_host.replace(Rc::new(move |box_port, options| {
        let (this, forwarding) = (this.clone(), forward_to_host(box_port, options));
        Box::pin(async move {
            let entry = Rc::new(Forwarded { forward: forwarding.await?, closed: Cell::new(false) });
            this.forwards.borrow_mut().push(entry.clone());
            Ok(entry as Rc<dyn BoxHostForward>)
        })
    }));

    let request = base.request.borrow().clone();
    let this = state.clone();
    base.request.replace(Rc::new(move |method, params, options| {
        if !matches!(method.as_str(), "proc.list" | "proc.signal" | "proc.release") {
            return request(method, params, options);
        }
        let answer = (|| {
            require_connected()?;
            let param = |name: &str| params.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();
            let entry = this.entry(&param("procId"));
            match method.as_str() {
                "proc.list" => {
                    let detached = this.detached.borrow();
                    let list: Vec<_> = detached
                        .iter()
                        .map(|(proc_id, entry)| BoxDetachedProcInfo {
                            proc_id: proc_id.clone(),
                            pid: entry.proc.pid().filter(|_| !entry.exited.get()),
                            running: !entry.exited.get(),
                            exit_code: entry.proc.exit_code(),
                            signal: entry.proc.signal_code(),
                            output_bytes: 0,
                            buffer_start: 0,
                            lost: None,
                            origin: rt::Origin::new(),
                        })
                        .collect();
                    return Ok(to_value(&list));
                }
                "proc.signal" => {
                    if let Some(entry) = entry {
                        entry.proc.kill(Signal::from_name(&param("signal")));
                    }
                }
                _ => {
                    if entry.is_some_and(|entry| !entry.exited.get()) {
                        return Err(Error::new("still running").with_code("BUSY"));
                    }
                    this.detached.borrow_mut().shift_remove(&param("procId"));
                }
            }
            Ok(Value::Null)
        })();
        Box::pin(async move { answer })
    }));
    (base, state)
}

struct Rig {
    _dir: TempDir,
    connection: Rc<LocalBoxConnection>,
    state: Rc<DetachedState>,
    vm: Rc<BoxBrowsers>,
    manager: Rc<BrowserManager>,
    page: rt::http::Server,
    page_url: String,
}
impl Rig {
    /// `t.after`.
    async fn done(self) {
        self.vm.stop().await;
        self.manager.shutdown().await;
        self.page.close().detach();
    }
    fn proc(&self, proc_id: &str) -> Rc<dyn BoxProcess> {
        self.state.entry(proc_id).unwrap().proc.clone()
    }
}
impl Drop for Rig {
    /// Whatever a failed assertion left running must not outlive the test.
    fn drop(&mut self) {
        for entry in self.state.detached.borrow().values().filter(|entry| !entry.exited.get()) {
            entry.proc.kill(Some(SIGKILL));
        }
    }
}

async fn rig() -> Rig {
    let dir = temp_dir("orq-vm-browser-");
    let (connection, state) = detached_local_box(dir.join("agent"));
    let boxes = fake_boxes();
    boxes.add(box_record("box-vm", |record| record.project = project("vm-app", PROJECT)), Some(connection.clone()));
    let vm = BoxBrowsers::new(BoxBrowsersDeps {
        installer: Some(installed(CHROME, false, "chromium is installed")),
        ..BoxBrowsersDeps::new(boxes.registry.clone(), boxes.hub.clone())
    });
    // No host Chromium: a Linux box project does not need one.
    let manager = manager(&vm, dir.join("browsers.json"), dir.join("host-profiles"));
    let page = rt::http::create_server(|_, res| {
        res.set_header("content-type", "text/html").unwrap();
        res.end_with("<!doctype html><title>Box page</title><h1>hello from the box</h1>");
    });
    page.listen((0, "127.0.0.1")).await.unwrap();
    let page_url = format!("http://127.0.0.1:{}/", page.port());
    Rig { _dir: dir, connection, state, vm, manager, page, page_url }
}

struct FrameSink(Deferred<Bytes>);
impl BrowserSink for FrameSink {
    fn on_frame(&self, jpeg: &Bytes) {
        self.0.resolve(jpeg.clone());
    }
    fn on_state(&self, _state: &BrowserStateMessage) {}
    fn on_picked(&self, _payload: &BrowserPickPayload) {}
    fn on_end(&self) {}
}

/// Subscribe; answers the first frame once one arrives (the subscribe primes one), and the subscription.
async fn subscribe_for_frame(manager: &Rc<BrowserManager>, id: &str) -> (Bytes, Subscription) {
    let frame = Deferred::new();
    let subscription = manager.subscribe(id, Rc::new(FrameSink(frame.clone()))).await.unwrap();
    let summary = manager.get(id).unwrap();
    assert_eq!(summary.status, BrowserStatus::Running, "{:?}", summary.error_message);
    (frame.promise().await, subscription)
}

fn next_update(manager: &BrowserManager, predicate: impl Fn(&BrowserSummary) -> bool + 'static) -> Promise<BrowserSummary> {
    let update = Deferred::new();
    let next = update.promise();
    manager.lifecycle.updated.on(move |summary| {
        if !update.is_settled() && predicate(summary) {
            update.resolve(summary.clone());
        }
    });
    next
}

fn is_alive(pid: Option<i64>) -> bool {
    pid.is_some_and(|pid| rt::process::kill(pid, Signal::NONE).is_ok())
}

async fn refused(port: i64) -> bool {
    match rt::net::connected((port as u16, "127.0.0.1")).await {
        Ok(socket) => {
            socket.destroy();
            false
        }
        Err(_) => true,
    }
}

#[track_caller]
fn assert_devtools_refused<T: std::fmt::Debug>(result: Result<T>) {
    let error = result.unwrap_err();
    assert_eq!((error.message(), error.downcast_ref::<BrowserError>().map(|error| error.status_code)), (VM_DEVTOOLS_REFUSED, Some(409)));
}

/// a Linux box project's tab runs Chromium in the box: frames, navigation, no DevTools, and nothing left after close
#[rt::test]
async fn a_linux_box_projects_tab_runs_chromium_in_the_box() {
    if skip() {
        return;
    }
    let r = rig().await;
    let created = r.manager.create(PROJECT, None).await.unwrap();
    assert_eq!(created.runs_in, Some(BrowserRunsIn::Box));

    let (frame, subscription) = subscribe_for_frame(&r.manager, &created.id).await;
    assert_eq!(frame[..2], [0xff, 0xd8], "a JPEG frame");
    let list = r.vm.list();
    let chrome = list.first().expect("one Chromium runs in the box");
    let exec = r.state.chrome_execs.borrow().last().cloned().unwrap();
    assert!(exec.args.iter().any(|arg| arg == "--headless=new") && exec.args.iter().any(|arg| arg == "--remote-debugging-port=0"));
    let proc = r.proc(&chrome.proc_id);
    assert!(is_alive(proc.pid()));

    // Navigation reaches the box's localhost (here: this machine's).
    r.manager.navigate(&created.id, BrowserNavAction::Goto, Some(&r.page_url)).await.unwrap();
    let summary = r.manager.get(&created.id).unwrap();
    assert_eq!(summary.title, "Box page");
    assert_eq!(summary.url, r.page_url);

    // The CDP endpoint is reached through the forward; DevTools is refused on the daemon's origin even with the tab running (its
    // frontend would be the box's).
    let debug_port = chrome.debug_port;
    let forward = r.state.forwards.borrow()[0].clone();
    assert_eq!(i64::from(forward.host_port()), debug_port);
    // Its box-side port is Orquester's own: the Browser tab's suggestions leave it out.
    assert_eq!(r.vm.own_ports("box-vm"), [forward.box_port()]);
    let version = rt::fetch(format!("http://127.0.0.1:{debug_port}/json/version"), ()).await.unwrap();
    assert_eq!(version.status(), 200);
    version.text().await.unwrap();
    assert_devtools_refused(r.manager.devtools_port(&created.id).await);
    assert_devtools_refused(r.manager.devtools_endpoint(&created.id).await);

    // The last tab closes: the process ends, is released, and the forward is gone.
    subscription.off();
    r.manager.close(&created.id).await.unwrap();
    assert!(proc.exit_code().is_some() || proc.signal_code().is_some(), "Chromium exited");
    assert!(!is_alive(proc.pid()));
    assert_eq!(r.state.detached.borrow().len(), 0, "released");
    assert!(r.state.all_closed());
    assert!(refused(debug_port).await);
    assert_eq!(r.vm.list(), []);
    assert_eq!(r.vm.own_ports("box-vm"), Vec::<u16>::new());
    r.done().await;
}

/// a dropped link evicts the box Chromium; the leftover is stopped on reconnect and Relaunch starts a new one
#[rt::test]
async fn a_dropped_link_evicts_the_box_chromium() {
    if skip() {
        return;
    }
    let r = rig().await;
    let created = r.manager.create(PROJECT, Some(&r.page_url)).await.unwrap();
    // The page is up before the link drops. TS only gets that from its priming screenshot, which waits for the first navigation;
    // here the first frame can be the blank page's.
    let loaded = next_update(&r.manager, |summary| summary.title == "Box page");
    let (_, first) = subscribe_for_frame(&r.manager, &created.id).await;
    loaded.await;
    let chrome = r.vm.list().remove(0);
    let leftover = r.proc(&chrome.proc_id);

    let lost = next_update(&r.manager, |summary| summary.status == BrowserStatus::Error);
    r.connection.set_connected(false);
    let summary = lost.await;
    assert_eq!(summary.error_message.as_deref(), Some("The connection to the VM dropped. Relaunch once it is back."));
    assert_eq!(r.vm.list(), [], "evicted");
    assert!(r.state.all_closed(), "its forward is closed");
    assert!(is_alive(leftover.pid()), "the box process outlives the link, as a detached one does");
    first.off();

    let stopped = Deferred::new();
    let exits = stopped.clone();
    let _exit = leftover.on_exit(move |_, _| _ = exits.resolve(()));
    r.connection.set_connected(true);
    stopped.promise().await;
    r.vm.sweep_connected().await.unwrap(); // queued behind the reconnect's sweep
    assert!(!is_alive(leftover.pid()), "the reconnect's sweep stopped the leftover");
    assert!(r.state.entry(&chrome.proc_id).is_none(), "and released it");

    // Relaunch: the tab's persisted URL loads again in a new Chromium.
    let reloaded = next_update(&r.manager, |next| next.status == BrowserStatus::Running && next.title == "Box page");
    r.manager.navigate(&created.id, BrowserNavAction::Reload, None).await.unwrap();
    let (_, second) = subscribe_for_frame(&r.manager, &created.id).await;
    reloaded.await;
    assert!(r.vm.list().first().is_some_and(|relaunched| relaunched.proc_id != chrome.proc_id), "a new Chromium");
    second.off();
    r.manager.close(&created.id).await.unwrap();
    assert_eq!(r.state.detached.borrow().len(), 0);
    r.done().await;
}

/// a sandbox failure in the box relaunches unsandboxed and says so; the daemon's shutdown ends it
#[rt::test]
async fn a_sandbox_failure_in_the_box_relaunches_unsandboxed() {
    if skip() {
        return;
    }
    let r = rig().await;
    r.state.sandbox_failures.set(1);
    let created = r.manager.create(PROJECT, None).await.unwrap();
    let (_, subscription) = subscribe_for_frame(&r.manager, &created.id).await;
    let execs = r.state.chrome_execs.borrow().clone();
    assert!(!execs[0].args.iter().any(|arg| arg == "--no-sandbox"));
    assert!(execs[1].args.iter().any(|arg| arg == "--no-sandbox"));
    assert!(!r.manager.get(&created.id).unwrap().sandboxed);
    subscription.off();

    let proc = r.proc(&r.vm.list()[0].proc_id);
    r.vm.stop().await;
    assert!(!is_alive(proc.pid()), "shutdown ends the box Chromium while the link is up");
    assert_eq!(r.state.detached.borrow().len(), 0);
    assert!(r.state.all_closed());
    r.done().await;
}

/// a Chromium channel that fails after the launch (an output overrun) closes that Chromium instead of crashing the daemon
#[rt::test]
async fn a_chromium_channel_that_fails_after_the_launch_closes_that_chromium() {
    if skip() {
        return;
    }
    let r = rig().await;
    let created = r.manager.create(PROJECT, None).await.unwrap();
    let (_, subscription) = subscribe_for_frame(&r.manager, &created.id).await;
    let chrome = r.vm.list().remove(0);
    let proc = r.proc(&chrome.proc_id);

    let dropped = next_update(&r.manager, |summary| summary.status == BrowserStatus::Crashed);
    // What the box client emits when orq-agent ends a viewer that fell behind the output buffer.
    proc.events().emit_error(&Error::new("the output buffer moved past offset 0").with_code("OUTPUT_OVERRUN"));
    dropped.await;
    subscription.off();
    assert_eq!(r.vm.list(), []);

    // The tab relaunches on its next subscribe, once the old Chromium is gone: its channel failed, so it was ended by its id
    // (proc.list, attach, SIGKILL) and released.
    let (_, again) = subscribe_for_frame(&r.manager, &created.id).await;
    assert!(!is_alive(proc.pid()));
    assert!(r.state.entry(&chrome.proc_id).is_none());
    let relaunched = r.vm.list().remove(0);
    assert_ne!(relaunched.proc_id, chrome.proc_id);
    again.off();

    // A shutdown waits for a close already under way.
    let closing = r.proc(&relaunched.proc_id);
    closing.events().emit_error(&Error::new("the output buffer moved past offset 0").with_code("OUTPUT_OVERRUN"));
    r.vm.stop().await;
    assert!(!is_alive(closing.pid()));
    assert_eq!(r.state.detached.borrow().len(), 0);
    r.done().await;
}
