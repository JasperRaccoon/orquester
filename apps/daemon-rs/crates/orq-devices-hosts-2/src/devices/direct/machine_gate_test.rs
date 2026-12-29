//! Port of apps/daemon/src/devices/direct/machine-gate.test.ts. The gate (`gate.mjs`) and the fake `tailscale` run under Node, as on a
//! machine.
use super::*;
use orq_api_5::api_pkg::{BoxOs, MachineProblemCode};
use orq_boxes_1::boxes::contracts::BoxProcess;
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use rt::fs::{MkdirOptions, sync};
use rt::http::{IncomingMessage, Server, ServerResponse, create_server};
use rt::process::{SIGKILL, kill, node_path};
use rt::testing::{TempDir, temp_dir};

/// A `tailscale` CLI that keeps its serve config in `$FAKE_TS_DIR/serve.json` (and refuses changes while `refuse` exists).
const FAKE_TAILSCALE: &str = r#"#!/usr/bin/env node
const fs = require("node:fs");
const path = require("node:path");
const dir = process.env.FAKE_TS_DIR;
const file = path.join(dir, "serve.json");
const read = () => { try { return JSON.parse(fs.readFileSync(file, "utf8")); } catch { return {}; } };
const args = process.argv.slice(2);
const name = "mac.tail.ts.net";
// The macOS app can try to open its GUI from a background process and exit successfully.
if (process.env.FAKE_TS_OS === "darwin" && process.env.TAILSCALE_BE_CLI !== "1") {
  console.log("The Tailscale GUI failed to start: Tailscale.CLIError error 3.");
  process.exit(0);
}
if (args[0] === "status") { console.log(JSON.stringify({ BackendState: "Running", Self: { DNSName: name + ".", TailscaleIPs: ["100.1.2.3"] }, CertDomains: [name] })); process.exit(0); }
if (args[0] === "debug") { console.log("{}"); process.exit(0); }
if (args[0] === "serve" && args[1] === "status") { console.log(JSON.stringify(read())); process.exit(0); }
if (args[0] === "serve") {
  if (fs.existsSync(path.join(dir, "refuse"))) { console.error("Access denied: serve config denied"); process.exit(1); }
  const port = Number(args.find((arg) => arg.startsWith("--https=")).slice(8));
  const config = read();
  config.TCP = config.TCP || {};
  config.Web = config.Web || {};
  if (args.includes("off")) { delete config.TCP[port]; delete config.Web[name + ":" + port]; }
  else { config.TCP[port] = { HTTPS: true }; config.Web[name + ":" + port] = { Handlers: { "/": { Proxy: args[args.length - 1] } } }; }
  fs.writeFileSync(file, JSON.stringify(config));
  process.exit(0);
}
process.exit(2);
"#;
/// No passwordless sudo here.
const FAKE_SUDO: &str = r#"#!/bin/sh
echo "sudo: a password is required" >&2
exit 1
"#;

#[derive(Default)]
struct Activity {
    viewers: Emitter<(String, i64)>,
}
impl DirectStreamActivity for Activity {
    fn viewers(&self, _: &str, device: &str, count: i64) {
        self.viewers.emit(&(device.to_owned(), count));
    }
    fn input(&self, _: &str, _: &str) {}
}
impl Activity {
    /// Resolves once `device` has `count` viewers.
    fn viewers_reach(&self, device: &str, count: i64) -> Promise<()> {
        let (reached, wanted) = (rt::Deferred::new(), (device.to_owned(), count));
        let promise = reached.promise();
        self.viewers.on(move |seen| {
            if *seen == wanted {
                reached.resolve(());
            }
        });
        promise
    }
}

/// `orq-agent`'s table of detached processes: one per id, a second start is refused while the first runs.
fn with_detached_procs(link: &LocalBoxConnection) {
    let procs: Rc<RefCell<IndexMap<String, Rc<dyn BoxProcess>>>> = Rc::default();
    let running = |proc: &Rc<dyn BoxProcess>| proc.exit_code().is_none() && proc.signal_code().is_none();
    let (exec, table) = (link.exec.borrow().clone(), procs.clone());
    link.exec.replace(Rc::new(move |options| {
        let Some(proc_id) = options.detach.as_ref().map(|detach| detach.proc_id.clone()) else { return exec(options) };
        if table.borrow().get(&proc_id).is_some_and(running) {
            let args = vec!["-c".to_owned(), "echo 'a detached process with this id is running' >&2; exit 1".to_owned()];
            return exec(BoxExecOptions { command: "/bin/sh".to_owned(), args, ..Default::default() });
        }
        let proc = exec(options)?;
        table.borrow_mut().insert(proc_id, proc.clone());
        Ok(proc)
    }));
    let request = link.request.borrow().clone();
    link.request.replace(Rc::new(move |method, params, options| {
        let answer = match method.as_str() {
            "proc.list" => procs.borrow().iter().map(|(proc_id, proc)| json!({ "procId": proc_id, "running": running(proc) })).collect(),
            "proc.signal" => {
                if let Some(proc) = procs.borrow().get(params["procId"].as_str().unwrap()) {
                    proc.kill(rt::process::Signal::from_name(params["signal"].as_str().unwrap()));
                }
                Value::Null
            }
            _ => return request(method, params, options),
        };
        Box::pin(async move { Ok(answer) })
    }));
}

/// A machine: a device root with a running (fake) hub, the fake CLIs on its PATH, and its box link.
struct Machine {
    root: TempDir,
    place: GatePlace,
    activity: Rc<Activity>,
    link: Rc<LocalBoxConnection>,
    hub: Server,
    gates: RefCell<Vec<Rc<DirectStreamGate>>>,
}

fn answer(request: &IncomingMessage, response: &ServerResponse) {
    if request.header("authorization").as_deref() != Some("Bearer hub-token") {
        response.write_head(401, ()).unwrap().end();
        return;
    }
    response.write_head(200, [("content-type", "application/octet-stream")]).unwrap();
    // A stream stays open while it is watched; anything else answers at once.
    if request.url().contains("stream.avcc") {
        response.write("frame");
    } else {
        response.end_with("ok");
    }
}

async fn machine(os: BoxOs) -> Machine {
    let root = temp_dir("orq-gate-");
    let (bin, ts_dir, hub_state) = (root.join("bin"), root.join("ts"), root.join("hub"));
    for dir in [&bin, &ts_dir, &hub_state] {
        sync::mkdir(dir, MkdirOptions::RECURSIVE).unwrap();
    }
    for (name, script) in [("bin/tailscale", FAKE_TAILSCALE), ("bin/sudo", FAKE_SUDO)] {
        sync::chmod(&root.write(name, script), 0o755).unwrap();
    }
    let hub = create_server(answer);
    hub.listen((0, "127.0.0.1")).await.unwrap();
    let state = json!({ "pid": rt::process::pid(), "port": hub.port(), "token": "hub-token" });
    let file = root.write(&format!("hub/server-{}.json", hub.port()), json::stringify(&state));
    sync::chmod(&file, 0o600).unwrap();

    let sys = BoxSysInfoOverrides { os: Some(os), ..Default::default() };
    let link = local_box_connection(LocalBoxConnectionOptions { sys, ..Default::default() });
    with_detached_procs(&link);
    let path = format!("{bin}:{}", rt::env::get("PATH").unwrap_or_default());
    let env = [("PATH", path), ("FAKE_TS_DIR", ts_dir), ("FAKE_TS_OS", os.as_str().to_owned())];
    let env = env.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
    let place = GatePlace { node_path: node_path(), hub_state_dir: hub_state, env };
    Machine { root, place, activity: Rc::default(), link, hub, gates: RefCell::default() }
}

impl Machine {
    fn gate(&self) -> Rc<DirectStreamGate> {
        let (link, root) = (self.link.clone(), self.root.path().to_owned());
        let made = DirectStreamGate::new(DirectStreamGateDeps {
            host_id: "box:mac".to_owned(),
            machine_name: Rc::new(|| "studio".to_owned()),
            machine_id: Rc::new(|| Some("ts:studio".to_owned())),
            connection: Rc::new(move || Some(link.clone())),
            root: Rc::new(move |_| root.clone()),
            activity: Some(self.activity.clone()),
            logger: rt::console::silent(),
            poll_ms: Some(20),
        });
        self.gates.borrow_mut().push(made.clone());
        made
    }

    /// Before a probe the machine's own environment is all a command gets: it finds the fake CLIs too.
    fn run_with_its_own_path(&self) {
        let (exec, own) = (self.link.exec.borrow().clone(), self.place.env.clone());
        self.link.exec.replace(Rc::new(move |mut options| {
            let mut env = own.clone();
            env.extend(options.env.take().unwrap_or_default());
            exec(BoxExecOptions { env: Some(env), ..options })
        }));
    }

    /// The link drops whenever a file whose path ends with `name` is read.
    fn drop_on_reading(&self, name: &'static str) {
        let read = self.link.read_file.borrow().clone();
        self.link.read_file.replace(Rc::new(move |path, options| {
            if path.ends_with(name) { Box::pin(async { Err(Error::new("the box disconnected").with_code(BOX_DISCONNECTED)) }) } else { read(path, options) }
        }));
    }

    fn gate_state(&self) -> Option<Value> {
        json::parse(&sync::read_file_to_string(&self.root.join("gate/state.json")).ok()?).ok()
    }

    fn gate_pid(&self) -> i64 {
        self.gate_state().unwrap()["pid"].as_i64().unwrap()
    }

    fn gate_port(&self) -> i64 {
        self.gate_state().unwrap()["port"].as_i64().unwrap()
    }

    fn serve_config(&self) -> Value {
        let text = sync::read_file_to_string(&self.root.join("ts/serve.json")).unwrap_or_else(|_| "{}".to_owned());
        json::parse(&text).unwrap()
    }

    async fn close(self) {
        for made in self.gates.take() {
            made.dispose().await;
        }
        if let Some(state) = self.gate_state() {
            // It may already be gone.
            let _ = kill(state["pid"].as_i64().unwrap(), SIGKILL);
        }
        self.hub.close_all_connections();
        self.hub.close().await.unwrap();
    }
}

/// a Mac's gate uses the Tailscale app in CLI mode, keeps another app's route, reports streams and survives a restart
#[rt::test]
async fn a_macs_gate_uses_the_tailscale_app_in_cli_mode_keeps_another_apps_route_reports_streams_and_survives_a_restart() {
    let m = machine(BoxOs::Darwin).await;
    // Another app already serves the first port Orquester would try.
    let others = json!({ "TCP": { "10043": { "HTTPS": true } }, "Web": { "mac.tail.ts.net:10043": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:3000" } } } } });
    m.root.write("ts/serve.json", json::stringify(&others));

    let first = m.gate();
    first.ensure(m.place.clone()).await;
    let port = m.gate_port();
    let direct = first.stream().unwrap();
    assert_eq!(direct.tailnet_url.as_deref(), Some("https://mac.tail.ts.net:10044"));
    assert_eq!(first.problems(), []);
    let served = m.serve_config();
    assert_eq!(served["Web"]["mac.tail.ts.net:10043"]["Handlers"]["/"]["Proxy"], "http://127.0.0.1:3000");
    assert_eq!(served["Web"]["mac.tail.ts.net:10044"]["Handlers"]["/"]["Proxy"], format!("http://127.0.0.1:{port}"));

    // A watched stream on the direct route reaches the hub proxy's counts, and its end too.
    let ticket = (direct.issue_ticket)(DeviceTicketInput { device: "SIM-1".to_owned(), expires_at: now_ms() + 60_000, origin: None });
    let ticket = encode_uri_component(&ticket);
    let watching = m.activity.viewers_reach("SIM-1", 1);
    let abort = AbortController::new();
    let url = format!("http://127.0.0.1:{port}/vendor/serve-sim/helper/SIM-1/stream.avcc?ticket={ticket}");
    let response = fetch(url, RequestInit { signal: Some(abort.signal()), ..Default::default() }).await.unwrap();
    assert_eq!(response.status(), 200);
    watching.await;
    let left = m.activity.viewers_reach("SIM-1", 0);
    abort.abort();
    left.await;

    // The daemon restarts: the running gate and its secret are found again (an earlier ticket still opens it).
    first.dispose().await;
    let second = m.gate();
    second.ensure(m.place.clone()).await;
    assert_eq!(m.gate_port(), port);
    assert_eq!(second.stream().unwrap().tailnet_url.as_deref(), Some("https://mac.tail.ts.net:10044"));
    let url = format!("http://127.0.0.1:{port}/vendor/serve-emu/api/screenshot?device=SIM-1&ticket={ticket}");
    let shot = fetch(url, RequestInit { method: Some("POST".to_owned()), ..Default::default() }).await.unwrap();
    assert_eq!(shot.status(), 200);

    // Idle: the gate stops and Orquester's route goes; the other app's stays.
    second.stop().await;
    assert!(second.stream().is_none());
    let after = m.serve_config();
    assert_eq!(after["Web"].as_object().unwrap().keys().collect::<Vec<_>>(), ["mac.tail.ts.net:10043"]);
    m.close().await;
}

/// a running gate that does not answer its status is ended before the new one starts
#[rt::test]
async fn a_running_gate_that_does_not_answer_its_status_is_ended_before_the_new_one_starts() {
    let m = machine(BoxOs::Linux).await;
    let first = m.gate();
    first.ensure(m.place.clone()).await;
    let pid = m.gate_pid();
    first.dispose().await;
    // Its secret is lost: the gate that runs refuses the new one.
    sync::unlink(&m.root.join("gate/config.json")).unwrap();
    let second = m.gate();
    second.ensure(m.place.clone()).await;
    assert!(second.stream().is_some());
    assert_ne!(m.gate_pid(), pid);
    assert_eq!(kill(pid, 0).unwrap_err().code(), Some("ESRCH"));
    m.close().await;
}

/// a machine whose Tailscale refuses serve changes gets no tailnet route and names the operator fix
#[rt::test]
async fn a_machine_whose_tailscale_refuses_serve_changes_gets_no_tailnet_route_and_names_the_operator_fix() {
    let m = machine(BoxOs::Linux).await;
    m.root.write("ts/refuse", "");
    let gate = m.gate();
    gate.ensure(m.place.clone()).await;
    assert_eq!(gate.stream().unwrap().tailnet_url, None);
    let problem = gate.problems().remove(0);
    assert_eq!(problem.code, MachineProblemCode::TailscaleNotOperator);
    assert!(rt::re!(r"^On studio: sudo tailscale set --operator=\S+$").test(problem.fix.as_deref().unwrap_or_default()));
    m.close().await;
}

/// a gate and serve route left by an earlier daemon run go with a stop before any start
#[rt::test]
async fn a_gate_and_serve_route_left_by_an_earlier_daemon_run_go_with_a_stop_before_any_start() {
    let m = machine(BoxOs::Linux).await;
    let first = m.gate();
    first.ensure(m.place.clone()).await;
    let pid = m.gate_pid();
    first.dispose().await;
    m.run_with_its_own_path();
    m.gate().stop().await;
    assert_eq!(kill(pid, 0).unwrap_err().code(), Some("ESRCH"));
    assert_eq!(m.serve_config()["Web"], json!({}));
    assert_eq!(sync::read_file_to_string(&m.root.join("gate/serve.json")).unwrap_err().code(), Some("ENOENT"));
    m.close().await;
}

/// a link lost while the serve record is read keeps the record for the next stop
#[rt::test]
async fn a_link_lost_while_the_serve_record_is_read_keeps_the_record_for_the_next_stop() {
    let m = machine(BoxOs::Linux).await;
    let first = m.gate();
    first.ensure(m.place.clone()).await;
    first.dispose().await;
    m.run_with_its_own_path();
    let read = m.link.read_file.borrow().clone();
    m.drop_on_reading("serve.json");
    m.gate().stop().await;
    assert_ne!(m.serve_config()["Web"], json!({}));
    m.link.read_file.replace(read);
    m.gate().stop().await;
    assert_eq!(m.serve_config()["Web"], json!({}));
    m.close().await;
}

/// a link lost while the gate's config is read keeps the secret there
#[rt::test]
async fn a_link_lost_while_the_gates_config_is_read_keeps_the_secret_there() {
    let m = machine(BoxOs::Linux).await;
    let first = m.gate();
    first.ensure(m.place.clone()).await;
    first.dispose().await;
    let config = m.root.join("gate/config.json");
    let before = sync::read_file_to_string(&config).unwrap();
    m.drop_on_reading("config.json");
    let second = m.gate();
    second.ensure(m.place.clone()).await;
    assert!(second.stream().is_none());
    assert_eq!(sync::read_file_to_string(&config).unwrap(), before);
    m.close().await;
}

/// a link lost for a moment while the gate starts does not fail its start
#[rt::test]
async fn a_link_lost_for_a_moment_while_the_gate_starts_does_not_fail_its_start() {
    let m = machine(BoxOs::Linux).await;
    let read = m.link.read_file.borrow().clone();
    let state_reads = Rc::new(Cell::new(0));
    let reads = state_reads.clone();
    m.link.read_file.replace(Rc::new(move |path, options| {
        reads.set(reads.get() + i32::from(path.ends_with("/state.json")));
        // The first looks for a running gate, the second for the one just started.
        if path.ends_with("/state.json") && reads.get() == 2 {
            return Box::pin(async { Err(Error::new("the box disconnected").with_code(BOX_DISCONNECTED)) });
        }
        read(path, options)
    }));
    let gate = m.gate();
    gate.ensure(m.place.clone()).await;
    assert!(gate.stream().is_some());
    assert!(state_reads.get() > 2);
    m.close().await;
}

/// a gate disposed while it starts keeps no forward to the machine
#[rt::test]
async fn a_gate_disposed_while_it_starts_keeps_no_forward_to_the_machine() {
    let m = machine(BoxOs::Linux).await;
    let gate = m.gate();
    let (read, starting) = (m.link.read_file.borrow().clone(), Rc::downgrade(&gate));
    m.link.read_file.replace(Rc::new(move |path, options| {
        let (state, reading, starting) = (path.ends_with("/state.json"), read(path, options), starting.upgrade());
        Box::pin(async move {
            if let Some(gate) = starting.filter(|_| state) {
                gate.dispose().await;
            }
            reading.await
        })
    }));
    gate.ensure(m.place.clone()).await;
    assert!(m.gate_state().is_some());
    assert!(gate.stream().is_none());
    m.close().await;
}
