//! Port of apps/daemon/src/devices/forwards.test.ts.
use super::super::test_support::{close, factory, of, open_android};
use super::super::testing::{FakeDeviceHost, FakeHostFactory, TestDeviceService, TestDeviceServiceOptions, start_test_device_service};
use super::*;
use super::super::service::ReleaseLeaseOptions;
use orq_api_5::api_pkg::{DeviceHostKind, DeviceLeaseCloseReason, DevicePlatform};
use orq_devices_1::devices::host::{DeviceHost, DeviceHostTool};
use rt::Promise;
use rt::json::Value;
use serde_json::json;
use rt::path::join;
use std::cell::Cell;

struct FakeListener {
    machine: DeviceMachine,
    port: u16,
    exact: bool,
    listening: u16,
    closed: Cell<bool>,
}
#[async_trait(?Send)]
impl DeviceListener for FakeListener {
    fn port(&self) -> u16 {
        self.listening
    }
    async fn alive(&self) -> rt::Result<bool> {
        Ok(!self.closed.get())
    }
    async fn close(&self) -> rt::Result<()> {
        self.closed.set(true);
        Ok(())
    }
}

/// The call a [`FakeLink`] holds until the test lets it go on.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Held {
    Connect,
    Listen,
}
struct Hold {
    during: Held,
    reached: Deferred<()>,
    go: Deferred<()>,
}

/// A link whose project is on `project`, where Metro answers when `metro`; it records listens and closes.
struct FakeLink {
    project: DeviceMachine,
    metro: bool,
    hold: Option<Hold>,
    /// The first stream [`DeviceForwardLink::connect`] gave.
    probe: Deferred<Duplex>,
    next: Cell<u16>,
    listens: RefCell<Vec<Rc<FakeListener>>>,
}
fn fake_link(project: DeviceMachine, metro: bool) -> Rc<FakeLink> {
    holding_link(project, metro, None)
}
fn holding_link(project: DeviceMachine, metro: bool, hold: Option<Hold>) -> Rc<FakeLink> {
    Rc::new(FakeLink { project, metro, hold, probe: Deferred::new(), next: Cell::new(21_000), listens: RefCell::default() })
}
impl FakeLink {
    async fn held(&self, call: Held) {
        if let Some(hold) = self.hold.as_ref().filter(|hold| hold.during == call) {
            hold.reached.resolve(());
            hold.go.promise().await;
        }
    }
}
#[async_trait(?Send)]
impl DeviceForwardLink for FakeLink {
    fn project_machine(&self, _thread_id: &str) -> DeviceMachine {
        self.project.clone()
    }
    async fn connect(&self, _machine: &DeviceMachine, port: u16) -> rt::Result<Duplex> {
        self.held(Held::Connect).await;
        let (mine, theirs) = Duplex::pair();
        self.probe.resolve(mine.clone());
        let answer = if self.metro && port == 8081 {
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\n\r\npackager-status:running"
        } else {
            "HTTP/1.1 404 Not Found\r\n\r\n"
        };
        let answering = theirs.clone();
        theirs.once_data_fn(move |_| answering.end_with(answer));
        Ok(mine)
    }
    async fn listen(&self, machine: &DeviceMachine, port: u16, _upstream: DeviceUpstream, options: DeviceListenOptions) -> rt::Result<Rc<dyn DeviceListener>> {
        self.held(Held::Listen).await;
        let listening = if options.exact { port } else { self.next.replace(self.next.get() + 1) };
        let entry = Rc::new(FakeListener { machine: machine.clone(), port, exact: options.exact, listening, closed: Cell::new(false) });
        self.listens.borrow_mut().push(entry.clone());
        Ok(entry)
    }
}

/// jasper, an own Linux machine; its first `adb reverse` call settles the promise.
fn jasper_host() -> (Rc<FakeDeviceHost>, Promise<Vec<String>>) {
    let host = FakeDeviceHost::new("box:jasper", DeviceHostKind::Byo, &[DevicePlatform::Android], "jasper (your Linux machine)");
    let info = json!({ "boxId": "jasper", "provider": "byo", "hourlyUsd": 0, "startedAt": "2026-11-22T00:00:00.000Z", "deadlineAt": null });
    host.box_info.replace(Some(of(info)));
    let reversed = Deferred::new();
    let first = reversed.promise();
    host.run_impl.replace(Rc::new(move |command, args| {
        if command == DeviceHostTool::Adb && args.iter().any(|arg| arg == "reverse") {
            reversed.resolve(args);
        }
        Box::pin(async { Ok(DeviceCommandResult::default()) })
    }));
    (host, first)
}

async fn start(link: &Rc<FakeLink>, factory: &Rc<FakeHostFactory>) -> TestDeviceService {
    let link = link.clone();
    let settings = json!({ "android": { "enabled": true }, "pool": { "placement": "pool-only" } });
    let options = TestDeviceServiceOptions::new(vec![factory.clone()]).settings(settings).deps(move |deps| deps.forward_link = Some(link));
    start_test_device_service(options).await.unwrap()
}

fn jasper_factory(host: &Rc<FakeDeviceHost>) -> Rc<FakeHostFactory> {
    factory(DeviceHostKind::Byo, DevicePlatform::Android, &[host])
}

fn ran(host: &FakeDeviceHost, line: &str) -> bool {
    host.runs.borrow().iter().any(|run| run.args.join(" ") == line)
}

fn forward(device_port: i64, target_port: i64, auto: bool) -> DevicePortForward {
    DevicePortForward { device_port, target_port, auto }
}

fn ask(device_port: i64, target_port: Option<i64>) -> orq_api_5::api_pkg::AddDevicePortForwardRequest {
    orq_api_5::api_pkg::AddDevicePortForwardRequest { device_port, target_port }
}

/// a device on another machine than its project gets Metro forwarded and adb reverse; forwards persist and close with the lease
#[rt::test]
async fn metro_is_forwarded_and_forwards_persist_and_close() {
    let link = fake_link(DeviceMachine::Host, true);
    let (host, first_reverse) = jasper_host();
    let t = start(&link, &jasper_factory(&host)).await;
    let lease = open_android(&t, "t1").await.unwrap().lease;
    let device = lease.device_id.clone().unwrap();
    assert_eq!(first_reverse.await, ["-s", &device, "reverse", "tcp:8081", "tcp:21000"]);
    // A change queued behind the automatic one sees it done.
    assert_eq!(t.service.remove_lease_forward(&lease.id, 9999).await.unwrap(), [forward(8081, 8081, true)]);
    let listens: Vec<_> = link.listens.borrow().iter().map(|entry| (entry.machine.clone(), entry.port, entry.exact)).collect();
    assert_eq!(listens, [(DeviceMachine::Box { box_id: "jasper".into() }, 8081, false)]);

    let forwards = t.service.add_lease_forward(&lease.id, ask(3000, Some(3001))).await.unwrap();
    assert_eq!(forwards, [forward(3000, 3001, false), forward(8081, 8081, true)]);
    assert!(ran(&host, &format!("-s {device} reverse tcp:3000 tcp:21001")));
    t.service.flush().await;
    let stored = rt::json::parse(&rt::fs::read_file_to_string(&join(&[&t.dir, "device-leases.json"])).await.unwrap()).unwrap();
    let ports: Vec<&Value> = stored["leases"][0]["forwards"].as_array().unwrap().iter().map(|entry| &entry["devicePort"]).collect();
    assert_eq!(ports, [3000, 8081]);

    close(&t, "t1", json!({ "device": lease.id })).await.unwrap();
    assert!(link.listens.borrow().iter().all(|entry| entry.closed.get()), "every listener closed");
    for port in [3000, 8081] {
        assert!(ran(&host, &format!("-s {device} reverse --remove tcp:{port}")));
    }
    t.cleanup().await.unwrap();
}

/// a device on its project's machine needs no forward; one whose host goes loses its listeners
#[rt::test]
async fn the_projects_own_machine_needs_no_forward_and_a_lost_host_closes_them() {
    let same = fake_link(DeviceMachine::Box { box_id: "jasper".into() }, true);
    let (host, _) = jasper_host();
    let t = start(&same, &jasper_factory(&host)).await;
    let lease = open_android(&t, "t1").await.unwrap().lease;
    assert_eq!(t.service.remove_lease_forward(&lease.id, 9999).await.unwrap(), []);
    // Asked for, a port on the same machine is `adb reverse` alone.
    t.service.add_lease_forward(&lease.id, ask(3000, None)).await.unwrap();
    assert!(same.listens.borrow().is_empty());
    assert!(ran(&host, &format!("-s {} reverse tcp:3000 tcp:3000", lease.device_id.unwrap())));
    t.cleanup().await.unwrap();

    let other = fake_link(DeviceMachine::Host, false);
    let (host, _) = jasper_host();
    let factory = jasper_factory(&host);
    let u = start(&other, &factory).await;
    let lease = open_android(&u, "t1").await.unwrap().lease;
    u.service.add_lease_forward(&lease.id, ask(3000, None)).await.unwrap();
    assert_eq!(other.listens.borrow().len(), 1, "no Metro on the project: only the asked-for port");
    let ctx = factory.ctx.borrow().clone().unwrap();
    ctx.remove_host(host.id());
    // Queued behind the lost lease's close.
    assert_eq!(u.service.remove_lease_forward(&lease.id, 3000).await.unwrap(), []);
    assert!(other.listens.borrow()[0].closed.get());
    u.cleanup().await.unwrap();
}

/// a device closed while its first forward is being made leaves nothing listening
#[rt::test]
async fn a_device_closed_while_its_first_forward_is_being_made_leaves_nothing_listening() {
    for during in [Held::Connect, Held::Listen] {
        let (reached, go) = (Deferred::new(), Deferred::new());
        let hold = Hold { during, reached: reached.clone(), go: go.clone() };
        let link = holding_link(DeviceMachine::Host, true, Some(hold));
        let (host, _) = jasper_host();
        let t = start(&link, &jasper_factory(&host)).await;
        let lease = open_android(&t, "t1").await.unwrap().lease;
        reached.promise().await;
        let release = {
            let (service, id) = (t.service.clone(), lease.id.clone());
            rt::spawn(async move { service.release_lease(&id, DeviceLeaseCloseReason::Agent, ReleaseLeaseOptions::default()).await.map(drop) })
        };
        if during == Held::Connect {
            release.clone().await;
        } else {
            rt::promise::after_microtasks(20).await;
        }
        go.resolve(());
        release.await;
        // The probe ends with its answer; what follows it is done by the next turn.
        let probe = link.probe.promise().await;
        if !probe.destroyed() {
            let closed = Deferred::new();
            let ended = closed.clone();
            probe.once_close(move || {
                ended.resolve(());
            });
            closed.promise().await;
        }
        rt::promise::after_microtasks(50).await;
        let closed: Vec<bool> = link.listens.borrow().iter().map(|entry| entry.closed.get()).collect();
        assert_eq!(closed, if during == Held::Connect { vec![] } else { vec![true] }, "{during:?}");
        t.cleanup().await.unwrap();
    }
}

/// a forward whose replacement fails is made again
#[rt::test]
async fn a_forward_whose_replacement_fails_is_made_again() {
    let link = fake_link(DeviceMachine::Host, false);
    let (host, _) = jasper_host();
    let t = start(&link, &jasper_factory(&host)).await;
    let lease = open_android(&t, "t1").await.unwrap().lease;
    let forwards = t.service.add_lease_forward(&lease.id, ask(3000, Some(3001))).await.unwrap();
    host.run_impl.replace(Rc::new(|_, args| {
        let exit_code = if args.iter().any(|arg| arg == "tcp:21001") { 1 } else { 0 };
        Box::pin(async move { Ok(DeviceCommandResult { exit_code, ..Default::default() }) })
    }));
    let error = t.service.add_lease_forward(&lease.id, ask(3000, Some(4000))).await.unwrap_err();
    assert!(error.message().contains("adb reverse for port 3000 failed"), "{error}");
    assert_eq!(t.service.lease_forwards(&lease.id).unwrap(), forwards);
    assert_eq!(link.listens.borrow().iter().map(|entry| entry.closed.get()).collect::<Vec<_>>(), [true, true, false]);
    let last = host.runs.borrow().last().unwrap().args.join(" ");
    assert_eq!(last, format!("-s {} reverse tcp:3000 tcp:21002", lease.device_id.unwrap()));
    t.cleanup().await.unwrap();
}

/// Not in the TS suite: this host's own loopback listener pipes both ways past a half close, takes another port only when it may, and
/// drops its connections when it closes.
#[rt::test]
async fn a_loopback_listener_pipes_and_closes() {
    let link = create_device_forward_link(DeviceForwardLinkInput { boxes: Rc::new(|| None), thread_project: Rc::new(|_| Some("/p".into())) });
    assert_eq!(link.project_machine("t1"), DeviceMachine::Host, "no box wiring: this host");
    let boxed = DeviceMachine::Box { box_id: "b".into() };
    assert_eq!(link.connect(&boxed, 1).await.err().unwrap().message(), "Ephemeral AI VMs is unavailable");

    // The project's server answers once the request ended.
    let project = create_server(ServerOptions { allow_half_open: true, ..Default::default() }, |client| {
        let (client, asked) = (client.clone(), Rc::new(RefCell::new(Vec::new())));
        let request = asked.clone();
        client.on_data(move |chunk| request.borrow_mut().extend_from_slice(chunk));
        let answering = client.clone();
        client.once_end(move || answering.end_with([b"got ".as_slice(), asked.borrow().as_slice()].concat()));
    });
    project.listen((0, "127.0.0.1")).await.unwrap();
    let (to, connecting) = (project.port(), link.clone());
    let upstream: DeviceUpstream = Rc::new(move || {
        let link = connecting.clone();
        Box::pin(async move { link.connect(&DeviceMachine::Host, to).await })
    });
    // The project's own port is taken: refused when it must be that one, else another.
    assert!(link.listen(&DeviceMachine::Host, to, upstream.clone(), DeviceListenOptions { exact: true }).await.is_err());
    let listener = link.listen(&DeviceMachine::Host, to, upstream.clone(), DeviceListenOptions { exact: false }).await.unwrap();
    assert_ne!(listener.port(), to);
    assert!(listener.alive().await.unwrap());

    let device = link.connect(&DeviceMachine::Host, listener.port()).await.unwrap();
    device.end_with("hello");
    assert_eq!(device.as_readable().collect_bytes().await.unwrap(), b"got hello"[..]);

    let open = link.connect(&DeviceMachine::Host, listener.port()).await.unwrap();
    open.on_error(|_| {});
    let closed = Deferred::new();
    let ended = closed.clone();
    open.once_close(move || {
        ended.resolve(());
    });
    open.as_readable().resume();
    open.write("x");
    listener.close().await.unwrap();
    open.end();
    closed.promise().await;
    assert!(!listener.alive().await.unwrap());
    listener.close().await.unwrap();
    // Another process may take a port the moment it is free, but not each time.
    let mut refused = false;
    for _ in 0..5 {
        let listener = link.listen(&DeviceMachine::Host, to, upstream.clone(), DeviceListenOptions { exact: false }).await.unwrap();
        listener.close().await.unwrap();
        refused |= link.connect(&DeviceMachine::Host, listener.port()).await.is_err();
    }
    assert!(refused, "a closed listener takes no connection");
    project.close().await.ok();
}

/// a client of a loopback listener that is gone before the upstream opened closes the upstream
#[rt::test]
async fn a_loopback_client_gone_before_the_upstream_opened_closes_it() {
    let link = create_device_forward_link(DeviceForwardLinkInput { boxes: Rc::new(|| None), thread_project: Rc::new(|_| None) });
    for reset in [true, false] {
        let (asked, opened): (Deferred<()>, Deferred<Duplex>) = (Deferred::new(), Deferred::new());
        let (asking, opening) = (asked.clone(), opened.promise());
        let upstream: DeviceUpstream = Rc::new(move || {
            asking.resolve(());
            let opening = opening.clone();
            Box::pin(async move { Ok(opening.await) })
        });
        let listener = link.listen(&DeviceMachine::Host, 0, upstream, DeviceListenOptions { exact: false }).await.unwrap();
        let client = net::create_connection((listener.port(), "127.0.0.1"));
        client.on_error(|_| {});
        client.resume();
        let gone: Deferred<()> = Deferred::new();
        let went = gone.clone();
        client.once_close(move || {
            went.resolve(());
        });
        asked.promise().await;
        if reset {
            client.reset_and_destroy();
        } else {
            listener.close().await.unwrap();
        }
        gone.promise().await;
        let (mine, _theirs) = Duplex::pair();
        let closed: Deferred<()> = Deferred::new();
        let ended = closed.clone();
        mine.once_close(move || {
            ended.resolve(());
        });
        opened.resolve(mine);
        closed.promise().await;
        listener.close().await.unwrap();
    }
}
