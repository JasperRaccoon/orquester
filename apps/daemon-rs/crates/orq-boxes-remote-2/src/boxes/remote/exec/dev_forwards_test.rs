//! Port of apps/daemon/src/boxes/remote/exec/dev-forwards.test.ts
use super::*;
use async_trait::async_trait;
use orq_api_5::api_pkg::RegistryKind;
use orq_boxes_client_1::boxes::testing::{LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_remote_1::boxes::remote::exec::testing::{FakeBoxes, box_record, fake_boxes};
use orq_config_3::config_pkg::StoredBoxProject;
use rt::events::Emitter;
use rt::testing::temp_dir;
use rt::http;
use rt::{Deferred, fetch};

const PROJECT: &str = "/srv/workspaces/acme/app";
const HOST_PROJECT: &str = "/srv/workspaces/acme/host-project";

fn session(status: SessionStatus) -> SessionSummary {
    SessionSummary {
        id: "s-1".into(),
        kind: RegistryKind::Shell,
        ref_id: "bash".into(),
        title: "Bash".into(),
        project_path: PROJECT.into(),
        cwd: PROJECT.into(),
        cols: 80,
        rows: 24,
        status,
        created_at: "x".into(),
        ..Default::default()
    }
}
fn tab(url: &str) -> BoxDevForwardTab {
    BoxDevForwardTab { id: "tab-1".into(), project_path: PROJECT.into(), url: url.into() }
}
fn port(port: u16, address: &str, command: &str) -> BoxListeningPort {
    BoxListeningPort { port, address: address.into(), pid: Some(1), command: Some(command.into()) }
}

struct Sessions {
    list: RefCell<Vec<SessionSummary>>,
    lifecycle: SessionLifecycle,
}
impl BoxDevForwardSessions for Sessions {
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        self.list.borrow().iter().filter(|session| project_path.is_none_or(|path| session.project_path == path)).cloned().collect()
    }
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
}
#[derive(Default)]
struct Browsers {
    tabs: RefCell<Vec<BoxDevForwardTab>>,
    lifecycle: BrowserLifecycle,
    /// `<tab id> <url>` of each load tried again.
    retried: RefCell<Vec<String>>,
    /// `<tab id> <url>` of each load replaced.
    replaced: RefCell<Vec<String>>,
}
impl BoxDevForwardBrowsers for Browsers {
    fn retry_failed_load(self: Rc<Self>, id: String, url: String) -> LocalBoxFuture<'static, Result<()>> {
        self.retried.borrow_mut().push(format!("{id} {url}"));
        Box::pin(async { Ok(()) })
    }
    fn replace_load(self: Rc<Self>, id: String, url: String) -> LocalBoxFuture<'static, Result<()>> {
        self.replaced.borrow_mut().push(format!("{id} {url}"));
        Box::pin(async { Ok(()) })
    }
    fn list(&self, project_path: Option<&str>) -> Vec<BoxDevForwardTab> {
        self.tabs.borrow().iter().filter(|tab| project_path.is_none_or(|path| tab.project_path == path)).cloned().collect()
    }
    fn lifecycle(&self) -> &BrowserLifecycle {
        &self.lifecycle
    }
}

/// A forward the rig hands out; its close is recorded.
struct FakeForward {
    host_port: u16,
    box_port: u16,
    closed: Rc<RefCell<Vec<u16>>>,
    events: Emitter<u16>,
}
#[async_trait(?Send)]
impl BoxHostForward for FakeForward {
    fn host_port(&self) -> u16 {
        self.host_port
    }
    fn box_port(&self) -> u16 {
        self.box_port
    }
    async fn close(&self) -> Result<()> {
        self.closed.borrow_mut().push(self.host_port);
        self.events.emit(&self.host_port);
        Ok(())
    }
}

#[derive(Default)]
struct RigOptions {
    ports: Option<Vec<BoxListeningPort>>,
    fake_forward: bool,
    browser_in_box: Option<bool>,
    own_ports: Option<Vec<u16>>,
    host_ports_in_use: Vec<u16>,
    saved: Option<BoxDevForwardSaved>,
}

struct Rig {
    connection: Rc<LocalBoxConnection>,
    boxes: FakeBoxes,
    forwards: Rc<BoxDevForwards>,
    /// `(box port, asked host port)`.
    forward_calls: Rc<RefCell<Vec<(u16, Option<u16>)>>>,
    closed: Rc<RefCell<Vec<u16>>>,
    forward_events: Emitter<u16>,
    sessions: Rc<Sessions>,
    browsers: Rc<Browsers>,
    /// `(message, port)` of each warning.
    warnings: Rc<RefCell<Vec<(String, Value)>>>,
}
impl Rig {
    fn next_closed(&self) -> Promise<u16> {
        let next = Deferred::new();
        let found = next.promise();
        self.forward_events.once(move |port| _ = next.resolve(*port));
        found
    }
    async fn suggest(&self, project_path: &str, sniffed: &[&str]) -> Vec<String> {
        let sniffed: Vec<String> = sniffed.iter().map(|url| (*url).to_owned()).collect();
        self.forwards.suggestions(project_path, &sniffed).await
    }
    fn browser(url: &str) -> BrowserSummary {
        BrowserSummary { id: "tab-1".into(), project_path: PROJECT.into(), url: url.into(), ..Default::default() }
    }
}

fn rig(options: RigOptions) -> Rig {
    let connection = local_box_connection(LocalBoxConnectionOptions { box_id: Some("box-1".into()), ..Default::default() });
    let forward_calls: Rc<RefCell<Vec<(u16, Option<u16>)>>> = Rc::default();
    let closed: Rc<RefCell<Vec<u16>>> = Rc::default();
    let forward_events: Emitter<u16> = Emitter::new();
    if options.fake_forward {
        let next = Cell::new(50_000);
        let in_use = options.host_ports_in_use;
        let (calls, closed, events) = (forward_calls.clone(), closed.clone(), forward_events.clone());
        connection.forward_to_host.replace(Rc::new(move |box_port, asked| {
            calls.borrow_mut().push((box_port, asked.host_port));
            if asked.host_port.is_some_and(|port| in_use.contains(&port)) {
                return Box::pin(async { Err(Error::new("listen EADDRINUSE").with_code("EADDRINUSE")) });
            }
            let host_port = asked.host_port.unwrap_or_else(|| next.replace(next.get() + 1));
            let forward: Rc<dyn BoxHostForward> = Rc::new(FakeForward { host_port, box_port, closed: closed.clone(), events: events.clone() });
            Box::pin(async move { Ok(forward) })
        }));
    }
    if let Some(ports) = options.ports {
        let request = connection.request.borrow().clone();
        connection.request.replace(Rc::new(move |method, params, options| {
            if method != "sys.ports" {
                return request(method, params, options);
            }
            let ports = rt::json::to_value(&ports);
            Box::pin(async move { Ok(ports) })
        }));
    }
    let boxes = fake_boxes();
    let project = StoredBoxProject { workspace: "acme".into(), name: "app".into(), path: PROJECT.into(), ..Default::default() };
    boxes.add(box_record("box-1", |record| record.project = Some(Some(project))), Some(connection.clone()));
    let sessions = Rc::new(Sessions { list: RefCell::new(vec![session(SessionStatus::Running)]), lifecycle: SessionLifecycle::default() });
    let browsers = Rc::new(Browsers::default());
    let registry = boxes.registry.clone();
    let warnings: Rc<RefCell<Vec<(String, Value)>>> = Rc::default();
    let warned = warnings.clone();
    let forwards = BoxDevForwards::new(BoxDevForwardDeps {
        logger: Some(Rc::new(move |message, meta| warned.borrow_mut().push((message.to_owned(), meta.get("port").cloned().unwrap_or_default())))),
        browser_runs_in_box: options
            .browser_in_box
            .map(|in_box| Rc::new(move |path: &str| in_box && matches!(registry.locate(path), ProjectLocation::Box { .. })) as Rc<dyn Fn(&str) -> bool>),
        own_ports: options
            .own_ports
            .map(|ports| Rc::new(move |box_id: &str| if box_id == "box-1" { ports.clone() } else { Vec::new() }) as Rc<dyn Fn(&str) -> Vec<u16>>),
        saved: options.saved,
        ..BoxDevForwardDeps::new(boxes.registry.clone(), boxes.hub.clone(), sessions.clone(), browsers.clone())
    });
    Rig { connection, boxes, forwards, forward_calls, closed, forward_events, sessions, browsers, warnings }
}

/// "a sniffed box dev server is suggested at its host forward, which really reaches it"
#[rt::test]
async fn a_sniffed_box_dev_server_is_suggested_at_its_host_forward_which_really_reaches_it() {
    let server = http::create_server(|_, response| response.end_with("hello from the box"));
    server.listen((0, "127.0.0.1")).await.unwrap();
    let port = server.port();
    let r = rig(RigOptions { ports: Some(Vec::new()), ..Default::default() });
    // The local double rejects a taken host port, as a real hub's forward does.
    let taken = BoxConnection::forward_to_host(&*r.connection, port, BoxForwardToHostOptions { host_port: Some(port) }).await.err().unwrap();
    assert_eq!(taken.code(), Some("EADDRINUSE"));
    // A port the box names gets a host port the host picks (here the same number is taken anyway).
    let sniffed = format!("http://localhost:{port}");
    let urls = r.suggest(PROJECT, &[&sniffed]).await;
    assert_eq!(urls.len(), 1);
    assert_ne!(Url::parse(&urls[0]).unwrap().port(), port.to_string());
    let body = fetch(&urls[0], fetch::RequestInit { headers: [("connection", "close")].into(), ..Default::default() }).await.unwrap().text().await.unwrap();
    assert_eq!(body, "hello from the box");
    // Asking again reuses the forward.
    assert_eq!(r.suggest(PROJECT, &[&sniffed]).await, urls);
    assert_eq!(r.forwards.list().len(), 1);
    r.forwards.dispose().await;
    server.close();
}

/// "box listening ports are offered (system daemons and privileged ports left out), each on a host port the host picks"
#[rt::test]
async fn box_listening_ports_are_offered_each_on_a_host_port_the_host_picks() {
    let ports = vec![
        port(22, "0.0.0.0", "sshd"),
        port(3000, "127.0.0.1", "node"),
        port(41641, "0.0.0.0", "/usr/sbin/tailscaled"),
        port(8000, "::", "python3"),
        port(9229, "10.0.0.5", "node"),
    ];
    let r = rig(RigOptions { fake_forward: true, ports: Some(ports), ..Default::default() });
    let urls = r.suggest(PROJECT, &["https://0.0.0.0:5173", "http://localhost:3000"]).await;
    // The suggestions point at the forwards; the box never chose a host port (no `host_port` asked).
    assert_eq!(urls, ["https://localhost:50000", "http://localhost:50001", "http://localhost:50002"]);
    assert_eq!(*r.forward_calls.borrow(), [(5173, None), (3000, None), (8000, None)]);
    let live: Vec<_> = r.forwards.list().iter().map(|forward| (forward.box_port, forward.host_port)).collect();
    assert_eq!(live, [(5173, Some(50000)), (3000, Some(50001)), (8000, Some(50002))]);
    r.forwards.dispose().await;
}

/// "forwards live while the project has sessions or a tab uses them; a destroyed box closes them"
#[rt::test]
async fn forwards_live_while_the_project_has_sessions_or_a_tab_uses_them_and_a_destroyed_box_closes_them() {
    let r = rig(RigOptions { fake_forward: true, ports: Some(Vec::new()), ..Default::default() });
    let urls = r.suggest(PROJECT, &["http://localhost:5173", "http://localhost:6006"]).await;
    assert_eq!(urls[0], "http://localhost:50000");
    r.browsers.tabs.replace(vec![tab(&format!("{}/app", urls[0]))]);
    r.forwards.sweep().await;
    assert_eq!(r.forwards.list().len(), 2, "an open session keeps every forward");

    r.sessions.list.replace(vec![session(SessionStatus::Exited)]);
    r.forwards.sweep().await;
    assert_eq!(*r.closed.borrow(), [50001]);
    assert_eq!(r.forwards.list().iter().map(|forward| forward.box_port).collect::<Vec<_>>(), [5173], "the tab's forward stays");

    let destroyed_close = r.next_closed();
    r.boxes.update("box-1", |record| record.state = "destroyed".into());
    assert_eq!(destroyed_close.await, 50000, "destruction closes the tab's forward before teardown");
    r.closed.borrow_mut().sort_unstable();
    assert_eq!(*r.closed.borrow(), [50000, 50001]);
    r.forwards.dispose().await;
}

/// "a box tab opened on localhost:<port> gets a same-port forward; host projects are untouched"
#[rt::test]
async fn a_box_tab_opened_on_localhost_gets_a_same_port_forward_and_host_projects_are_untouched() {
    let r = rig(RigOptions { fake_forward: true, ports: Some(Vec::new()), ..Default::default() });
    r.browsers.lifecycle.created.emit(&Rig::browser("http://localhost:7000/"));
    r.forwards.restore(None).await;
    assert_eq!(*r.forward_calls.borrow(), [(7000, Some(7000))]);
    assert_eq!(r.suggest(HOST_PROJECT, &["http://localhost:1234"]).await, ["http://localhost:1234"]);
    r.connection.set_connected(false);
    assert!(r.suggest(PROJECT, &["http://localhost:5173"]).await.is_empty(), "nothing to suggest while the box is away");
    r.forwards.dispose().await;
}

/// "localhost:<box port> gets its same-port forward also when a suggestion forwarded that port elsewhere"
#[rt::test]
async fn localhost_box_port_gets_its_same_port_forward_also_when_a_suggestion_forwarded_it_elsewhere() {
    let r = rig(RigOptions { fake_forward: true, ports: Some(Vec::new()), ..Default::default() });
    let suggested = r.suggest(PROJECT, &["http://localhost:5173"]).await;
    assert_eq!(r.forwards.address_for(PROJECT, "http://localhost:5173/app").await.unwrap(), "http://localhost:5173/app");
    assert_eq!(r.forwards.address_for(PROJECT, "http://localhost:50000/").await.unwrap(), "http://localhost:50000/");
    assert_eq!(*r.forward_calls.borrow(), [(5173, None), (5173, Some(5173))]);
    assert_eq!(r.suggest(PROJECT, &["http://localhost:5173"]).await, suggested);
    r.forwards.dispose().await;
}

/// "a box tab on a port the host has in use loads a forward on a free port, never what the host has there"
#[rt::test]
async fn a_box_tab_on_a_port_the_host_has_in_use_loads_a_forward_on_a_free_port() {
    let r = rig(RigOptions { fake_forward: true, ports: Some(Vec::new()), host_ports_in_use: vec![3000], ..Default::default() });
    assert_eq!(r.forwards.address_for(PROJECT, "http://localhost:3000/app?q=1").await.unwrap(), "http://localhost:50000/app?q=1");
    let live: Vec<_> = r.forwards.list().iter().map(|forward| (forward.box_port, forward.host_port)).collect();
    assert_eq!(live, [(3000, Some(50000))]);
    // The host's own tab keeps the host's port.
    assert_eq!(r.forwards.address_for(HOST_PROJECT, "http://localhost:3000/").await.unwrap(), "http://localhost:3000/");
    r.connection.set_connected(false);
    let away = r.forwards.address_for(PROJECT, "http://localhost:3000/").await.unwrap_err();
    assert_eq!(away.code(), Some("BOX_NOT_READY"));
    r.forwards.dispose().await;
}

/// "a tab a link took to a port the host has in use is moved to the box's own server; the refused port is logged once per tab"
#[rt::test]
async fn a_tab_a_link_took_to_a_port_the_host_has_in_use_is_moved() {
    let r = rig(RigOptions { fake_forward: true, ports: Some(Vec::new()), host_ports_in_use: vec![3000], ..Default::default() });
    let url = "http://localhost:3000/a";
    for id in ["tab-1", "tab-1", "tab-2"] {
        r.browsers.lifecycle.updated.emit(&BrowserSummary { id: id.into(), ..Rig::browser(url) });
        rt::promise::after_microtasks(20).await;
    }
    let moved = ["tab-1 http://localhost:3000/a", "tab-1 http://localhost:3000/a", "tab-2 http://localhost:3000/a"];
    assert_eq!(*r.browsers.replaced.borrow(), moved);
    let refused = ("box port forward failed".to_owned(), Value::from(3000));
    assert_eq!(*r.warnings.borrow(), [refused.clone(), refused]);
    // The host's own tab keeps the host's service.
    r.browsers.lifecycle.updated.emit(&BrowserSummary { project_path: HOST_PROJECT.into(), ..Rig::browser(url) });
    rt::promise::after_microtasks(20).await;
    assert_eq!(r.browsers.replaced.borrow().len(), 3);
    r.forwards.dispose().await;
}

/// "a page that failed without its forward loads again once: when the forward is made, and when its box is back"
#[rt::test]
async fn a_page_that_failed_without_its_forward_loads_again_once() {
    let r = rig(RigOptions { fake_forward: true, ports: Some(Vec::new()), host_ports_in_use: vec![3000], ..Default::default() });
    let url = "http://localhost:4000/";
    // The host has the port of tab-3 in use: loading it again is what finds it another.
    let taken = BoxDevForwardTab { id: "tab-3".into(), ..tab("http://localhost:3000/") };
    r.browsers.tabs.replace(vec![tab(url), taken, BoxDevForwardTab { id: "tab-2".into(), project_path: HOST_PROJECT.into(), url: url.into() }]);
    r.browsers.lifecycle.updated.emit(&Rig::browser(url));
    rt::promise::after_microtasks(20).await;
    assert_eq!(*r.browsers.retried.borrow(), ["tab-1 http://localhost:4000/"]);
    r.browsers.lifecycle.updated.emit(&Rig::browser(url));
    rt::promise::after_microtasks(20).await;
    assert_eq!(r.browsers.retried.borrow().len(), 1, "its forward was there already");
    r.connection.set_connected(false);
    r.connection.set_connected(true);
    rt::promise::after_microtasks(20).await;
    let mut again = r.browsers.retried.borrow()[1..].to_vec();
    again.sort();
    assert_eq!(again, ["tab-1 http://localhost:4000/", "tab-3 http://localhost:3000/"]);
    r.forwards.dispose().await;
}

/// "a tab on a suggested address reaches the same dev server after a restart"
#[rt::test]
async fn a_tab_on_a_suggested_address_reaches_the_same_dev_server_after_a_restart() {
    let dir = temp_dir("orq-dev-forwards-");
    let saved = BoxDevForwardSaved {
        file: dir.join("dev-forwards.json"),
        write_json: Rc::new(|file, value| Box::pin(async move { rt::fs::write_file(&file, rt::json::stringify(&value)).await })),
    };
    let options = || RigOptions { fake_forward: true, ports: Some(Vec::new()), saved: Some(saved.clone()), ..Default::default() };
    let before = rig(options());
    let url = format!("{}/app", before.suggest(PROJECT, &["http://localhost:5173"]).await[0]);
    before.browsers.tabs.replace(vec![tab(&url)]);
    before.browsers.lifecycle.updated.emit(&Rig::browser(&url));
    before.forwards.dispose().await;

    let after = rig(options());
    after.browsers.tabs.replace(vec![tab(&url)]);
    after.forwards.restore(None).await;
    assert_eq!(*after.forward_calls.borrow(), [(5173, Some(50000))]);
    after.forwards.dispose().await;
}

/// "the VM browser's own debugging port in the box is never offered as a dev server"
#[rt::test]
async fn the_vm_browsers_own_debugging_port_in_the_box_is_never_offered_as_a_dev_server() {
    let ports = vec![port(37225, "127.0.0.1", "chrome"), port(8000, "0.0.0.0", "python3")];
    let r = rig(RigOptions { fake_forward: true, browser_in_box: Some(true), own_ports: Some(vec![37225]), ports: Some(ports), ..Default::default() });
    assert_eq!(r.suggest(PROJECT, &["http://127.0.0.1:37225/json"]).await, ["http://localhost:8000"]);
    r.forwards.dispose().await;
}

/// "a box project whose Chromium runs in the box is offered box-local addresses and gets no forward"
#[rt::test]
async fn a_box_project_whose_chromium_runs_in_the_box_is_offered_box_local_addresses_and_gets_no_forward() {
    let ports = vec![port(22, "0.0.0.0", "sshd"), port(3000, "127.0.0.1", "node"), port(8000, "::", "python3")];
    let r = rig(RigOptions { fake_forward: true, browser_in_box: Some(true), ports: Some(ports), ..Default::default() });
    let urls = r.suggest(PROJECT, &["https://0.0.0.0:5173/app", "http://127.0.0.1:3000"]).await;
    assert_eq!(urls, ["https://localhost:5173", "http://localhost:3000", "http://localhost:8000"]);
    // A tab opened or navigated on a box port, and a restore after a reconnect: still no forward.
    r.browsers.tabs.replace(vec![tab("http://localhost:7000/")]);
    r.browsers.lifecycle.created.emit(&Rig::browser("http://localhost:7000/"));
    r.browsers.lifecycle.updated.emit(&Rig::browser("http://localhost:3000/"));
    r.forwards.restore(None).await;
    assert!(r.forward_calls.borrow().is_empty());
    assert!(r.forwards.list().is_empty());
    // Host projects are untouched either way; nothing is offered while the box is away.
    assert_eq!(r.suggest(HOST_PROJECT, &["http://localhost:1234"]).await, ["http://localhost:1234"]);
    r.connection.set_connected(false);
    assert!(r.suggest(PROJECT, &["http://localhost:5173"]).await.is_empty());
    r.forwards.dispose().await;
}

/// "a box project whose Chromium stays on the host keeps the forwards"
#[rt::test]
async fn a_box_project_whose_chromium_stays_on_the_host_keeps_the_forwards() {
    let r = rig(RigOptions { fake_forward: true, browser_in_box: Some(false), ports: Some(Vec::new()), ..Default::default() });
    assert_eq!(r.suggest(PROJECT, &["http://localhost:5173"]).await, ["http://localhost:50000"]);
    r.browsers.lifecycle.created.emit(&Rig::browser("http://localhost:7000/"));
    r.forwards.restore(None).await;
    assert_eq!(*r.forward_calls.borrow(), [(5173, None), (7000, Some(7000))]);
    r.forwards.dispose().await;
}
