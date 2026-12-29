//! Port of apps/daemon/src/tailnet/service.test.ts.
use super::*;
use orq_boxes_service_1::boxes::tailscale::local::{CommandRunner, LocalTailscaleDeps, RunResult, create_local_tailscale};
use rt::testing::{TempDir, temp_dir};
use rt::time::advance;
use serde_json::json;

const NAME: &str = "ryzen7700.taila64f1b.ts.net";
const USER: &str = "orquester";
const DAEMON: &str = "http://127.0.0.1:47831";

fn denied(stderr: &str) -> Error {
    Error::new(format!("Command failed\n{stderr}")).with_prop("code", 1).with_prop("stderr", stderr).with_prop("stdout", "")
}

/// `tailscale` and `sudo` on a fake machine: serve routes by port, the operator, what sudo -n may run.
struct FakeTailscale {
    /// Signed out or stopped, so no serve route can be read.
    stopped: Cell<bool>,
    routes: RefCell<IndexMap<u16, String>>,
    operator: RefCell<Option<String>>,
    /// `sudo -n` runs these without a password (a prefix of the command after `sudo -n`).
    sudo_allows: RefCell<Vec<String>>,
    calls: RefCell<Vec<String>>,
}
impl Default for FakeTailscale {
    fn default() -> Self {
        Self { stopped: Cell::default(), routes: RefCell::default(), operator: RefCell::new(Some(USER.to_owned())), sudo_allows: RefCell::default(), calls: RefCell::default() }
    }
}
impl FakeTailscale {
    fn serve_status(&self) -> Value {
        let routes = self.routes.borrow();
        if routes.is_empty() {
            return json!({});
        }
        let tcp: Map<String, Value> = routes.keys().map(|port| (port.to_string(), json!({ "HTTPS": true }))).collect();
        let web = |(port, target): (&u16, &String)| (format!("{NAME}:{port}"), json!({ "Handlers": { "/": { "Proxy": target } } }));
        json!({ "TCP": tcp, "Web": routes.iter().map(web).collect::<Map<String, Value>>() })
    }

    fn tailscale(&self, args: &[String], root: bool) -> rt::Result<String> {
        let line = args.join(" ");
        match line.as_str() {
            "status --json" => {
                let own = json!({ "DNSName": format!("{NAME}."), "TailscaleIPs": ["100.80.44.62"] });
                let state = if self.stopped.get() { "Stopped" } else { "Running" };
                return Ok(json::stringify(&json!({ "BackendState": state, "Self": own, "CertDomains": [NAME] })));
            }
            "serve status --json" => return Ok(json::stringify(&self.serve_status())),
            "debug prefs" => {
                let prefs = self.operator.borrow().as_ref().map_or(json!({}), |operator| json!({ "OperatorUser": operator }));
                return Ok(json::stringify(&prefs));
            }
            _ => {}
        }
        if let Some(set) = rt::re!(r"^set --operator=(\S+)$").exec(&line) {
            if !root {
                return Err(denied("Access denied: prefs write access denied"));
            }
            *self.operator.borrow_mut() = Some(set.str(1).to_owned());
            return Ok(String::new());
        }
        if !root && self.operator.borrow().as_deref() != Some(USER) {
            return Err(denied("Access denied: serve config denied. Use 'sudo tailscale set --operator=$USER'"));
        }
        if let Some(serve) = rt::re!(r"^serve --bg --https=(\d+) (\S+)$").exec(&line) {
            self.routes.borrow_mut().insert(serve.str(1).parse().unwrap(), serve.str(2).to_owned());
            return Ok(String::new());
        }
        if let Some(off) = rt::re!(r"^serve --https=(\d+) off$").exec(&line) {
            self.routes.borrow_mut().shift_remove(&off.str(1).parse::<u16>().unwrap());
            return Ok(String::new());
        }
        Err(denied(&format!("unexpected: tailscale {line}")))
    }

    fn run(&self, file: &str, args: &[String]) -> rt::Result<RunResult> {
        self.calls.borrow_mut().push(format!("{file} {}", args.join(" ")));
        let answer = |stdout: String| RunResult { stdout, stderr: String::new() };
        if file == "tailscale" {
            return self.tailscale(args, false).map(answer);
        }
        let command = args[1..].join(" ");
        if args[0] != "-n" || !self.sudo_allows.borrow().iter().any(|allowed| command.starts_with(allowed)) {
            return Err(denied("sudo: a password is required"));
        }
        if command == "true" {
            return Ok(answer(String::new()));
        }
        self.tailscale(&args[2..], true).map(answer)
    }

    fn route(&self, port: u16) -> Option<String> {
        self.routes.borrow().get(&port).cloned()
    }

    fn ports(&self) -> Vec<u16> {
        self.routes.borrow().keys().copied().collect()
    }
}

type Waiter = (Box<dyn Fn(&TailnetChangedPayload) -> bool>, Deferred<TailnetChangedPayload>);

/// What the test's world looks like to the service.
#[derive(Default)]
struct World {
    ts: FakeTailscale,
    /// Ports something listens on (127.0.0.1, unless listed in `only_v6`).
    listening: RefCell<IndexSet<u16>>,
    only_v6: RefCell<IndexSet<u16>>,
    daemon: RefCell<DaemonHttpAddress>,
    events: RefCell<Vec<TailnetChangedPayload>>,
    waiters: RefCell<Vec<Waiter>>,
}
impl World {
    /// The next published event that satisfies `matches`.
    fn next_event(&self, matches: impl Fn(&TailnetChangedPayload) -> bool + 'static) -> Promise<TailnetChangedPayload> {
        let event = Deferred::new();
        self.waiters.borrow_mut().push((Box::new(matches), event.clone()));
        event.promise()
    }

    fn published(&self, payload: TailnetChangedPayload) {
        self.events.borrow_mut().push(payload.clone());
        self.waiters.borrow_mut().retain(|(matches, event)| {
            let hit = matches(&payload);
            if hit {
                event.resolve(payload.clone());
            }
            !hit
        });
    }
}

struct Harness {
    world: Rc<World>,
    service: Rc<dyn TailnetService>,
    dir: TempDir,
}

fn harness(setup: impl FnOnce(&FakeTailscale), more: impl FnOnce(&mut TailnetServiceDeps)) -> Harness {
    let dir = temp_dir("orq-tailnet-");
    let world = Rc::new(World::default());
    setup(&world.ts);
    world.listening.borrow_mut().insert(47831);
    *world.daemon.borrow_mut() = DaemonHttpAddress { host: "127.0.0.1".to_owned(), port: 47831 };
    let (cli, address, daemon, probed, events) = (world.clone(), world.clone(), world.clone(), world.clone(), world.clone());
    let run: CommandRunner = Rc::new(move |file, args, _| {
        let cli = cli.clone();
        Box::pin(async move { cli.ts.run(&file, &args) })
    });
    let local = create_local_tailscale(LocalTailscaleDeps {
        run: Some(run),
        user: Some(Rc::new(|| USER.to_owned())),
        is_root: Some(Rc::new(|| false)),
        ..LocalTailscaleDeps::new(Rc::new(move || address.daemon.borrow().clone()))
    });
    let mut deps = TailnetServiceDeps {
        local,
        file: dir.join("tailnet.json"),
        write_json: Rc::new(|file, value| Box::pin(async move { rt::fs::write_file(&file, json::stringify(&value)).await })),
        listening: Rc::new(move || Some(daemon.daemon.borrow().clone())),
        probe: Some(Rc::new(move |target| {
            let host = if probed.only_v6.borrow().contains(&target.port) { "::1" } else { "127.0.0.1" };
            let listens = probed.listening.borrow().contains(&target.port) && target.host == host;
            Box::pin(async move { listens })
        })),
        host_port_for: None,
        publish: Rc::new(move |payload| events.published(payload)),
        address_users: None,
        logger: None,
    };
    more(&mut deps);
    Harness { world, service: create_tailnet_service(deps), dir }
}

fn refusal_of<T: std::fmt::Debug>(result: rt::Result<T>) -> TailnetError {
    result.unwrap_err().downcast_ref::<TailnetError>().unwrap().clone()
}

fn problem_of<T: std::fmt::Debug>(result: rt::Result<T>) -> MachineProblem {
    refusal_of(result).problem.unwrap()
}

fn share_input(port: i64, thread_id: Option<&str>) -> SharePreviewInput {
    SharePreviewInput { port, thread_id: thread_id.map(str::to_owned), project_path: None }
}

fn only_of(thread_id: &str) -> StopPreviewOptions {
    StopPreviewOptions { thread_id: Some(thread_id.to_owned()) }
}

fn ports_of(previews: &[TailnetPreviewShare]) -> Vec<i64> {
    previews.iter().map(|preview| preview.port).collect()
}

/// The chat each share names.
fn sharers(service: &Rc<dyn TailnetService>) -> Vec<Option<String>> {
    service.previews(None).into_iter().map(|preview| preview.thread_id).collect()
}

/// every 30 s the route is recreated when deleted, repointed when the daemon moved, and never taken from another app
#[rt::test(paused)]
async fn every_30_s_the_route_is_recreated_when_deleted_repointed_when_the_daemon_moved_and_never_taken_from_another_app() {
    let Harness { world, service, dir: _dir } = harness(|_| {}, |_| {});
    let ts = &world.ts;
    service.start().await;
    assert_eq!(service.https_status().await.unwrap().serve_state, TailnetServeState::Off);

    let enabled = service.enable_https().await.unwrap();
    assert_eq!(enabled.serve_state, TailnetServeState::Serving);
    assert_eq!(enabled.url, Some(format!("https://{NAME}:10000")));
    assert_eq!(ts.route(10000).as_deref(), Some(DAEMON));

    // Someone deletes the route: the next check recreates it.
    ts.routes.borrow_mut().shift_remove(&10000);
    let repaired = world.next_event(|payload| payload.https.serve_state == TailnetServeState::Serving);
    advance(TAILNET_CHECK_INTERVAL_MS as u64).await;
    repaired.await;
    assert_eq!(ts.route(10000).as_deref(), Some(DAEMON));
    assert!(world.events.borrow().iter().any(|payload| payload.https.serve_state == TailnetServeState::Repairing));
    service.check().await.unwrap();

    // The daemon now listens on another port; its old one is dead: Orquester's own route follows it.
    world.daemon.borrow_mut().port = 47900;
    *world.listening.borrow_mut() = IndexSet::from([47900]);
    let moved = world.next_event(|payload| payload.https.serve_state == TailnetServeState::Serving);
    advance(TAILNET_CHECK_INTERVAL_MS as u64).await;
    moved.await;
    assert_eq!(ts.route(10000).as_deref(), Some("http://127.0.0.1:47900"));
    service.check().await.unwrap();

    // Another live app took the port: left alone, and the problem says how to fix it.
    let other = "http://127.0.0.1:3000";
    ts.routes.borrow_mut().insert(10000, other.to_owned());
    world.listening.borrow_mut().insert(3000);
    let taken = world.next_event(|payload| payload.https.serve_state == TailnetServeState::Taken);
    advance(TAILNET_CHECK_INTERVAL_MS as u64).await;
    let problem = taken.await.https.problem.unwrap();
    assert_eq!(ts.route(10000).as_deref(), Some(other));
    assert_eq!(problem.code, MachineProblemCode::ServePortTaken);
    assert!(problem.fix.unwrap().contains("port 10001"));
    assert!(!ts.calls.borrow().iter().any(|line| line.ends_with(other)));
    service.stop().await;
}

/// a route already serving the daemon is adopted; turning it off asks first while boxes dial it, then removes only Orquester's own route
#[rt::test]
async fn a_route_already_serving_the_daemon_is_adopted_turning_it_off_asks_first_while_boxes_dial_it_then_removes_only_orquesters_own_route() {
    let asked: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let asking = asked.clone();
    let Harness { world, service, dir } = harness(
        |ts| ts.routes.borrow_mut().extend([(10000, DAEMON.to_owned()), (10001, "http://127.0.0.1:3000".to_owned())]),
        |deps| {
            deps.address_users = Some(Rc::new(move |addresses| {
                asking.borrow_mut().push(addresses.to_vec());
                vec!["Tailscale-mode boxes".to_owned()]
            }));
        },
    );
    service.start().await;
    let address = format!("https://{NAME}:10000");
    assert_eq!(service.https_status().await.unwrap().url.as_ref(), Some(&address));
    let stored = json::parse(&rt::fs::read_file_to_string(&dir.join("tailnet.json")).await.unwrap()).unwrap();
    assert_eq!(stored["https"]["enabled"], true);
    assert_eq!(stored["https"]["port"], 10000);
    assert_eq!(stored["https"]["target"], DAEMON);

    let refusal = refusal_of(service.disable_https(DisableHttpsOptions::default()).await);
    assert_eq!(refusal.code, TailnetErrorCode::TailnetConfirmRequired);
    assert_eq!(refusal.users, Some(vec!["Tailscale-mode boxes".to_owned()]));
    assert_eq!(*asked.borrow(), [vec![address]]);
    assert!(world.ts.route(10000).is_some(), "nothing removed without the confirm");

    let off = service.disable_https(DisableHttpsOptions { confirm: true }).await.unwrap();
    assert_eq!(off.serve_state, TailnetServeState::Off);
    assert_eq!(world.ts.ports(), [10001]);
    let removals: Vec<String> = world.ts.calls.borrow().iter().filter(|line| line.ends_with(" off")).cloned().collect();
    assert_eq!(removals, ["tailscale serve --https=10000 off"]);
    service.check().await.unwrap();
    assert!(world.ts.route(10000).is_none(), "not recreated once turned off");
    service.stop().await;
}

/// without operator rights setup names the fix; after the operator grant serve changes need no sudo
#[rt::test]
async fn without_operator_rights_setup_names_the_fix_after_the_operator_grant_serve_changes_need_no_sudo() {
    let setup = |ts: &FakeTailscale| {
        *ts.operator.borrow_mut() = None;
        // A sudoers rule for exactly this command, no blanket passwordless sudo.
        *ts.sudo_allows.borrow_mut() = vec![format!("tailscale set --operator={USER}")];
    };
    let Harness { world, service, dir: _dir } = harness(setup, |_| {});
    let ts = &world.ts;
    service.start().await;
    assert!(!service.https_status().await.unwrap().operator_ok);
    let problem = problem_of(service.enable_https().await);
    assert_eq!(problem.code, MachineProblemCode::TailscaleNotOperator);
    assert!(problem.fix.unwrap().contains("sudo tailscale set --operator=orquester"));

    assert!(service.set_operator().await.unwrap().operator_ok);
    assert!(ts.calls.borrow().contains(&format!("sudo -n tailscale set --operator={USER}")));
    let before = ts.calls.borrow().len();
    assert_eq!(service.enable_https().await.unwrap().serve_state, TailnetServeState::Serving);
    let after = ts.calls.borrow()[before..].to_vec();
    assert!(after.contains(&format!("tailscale serve --bg --https=10000 {DAEMON}")));
    assert!(!after.iter().any(|line| line.starts_with("sudo")));
    service.stop().await;
}

/// the operator grant without passwordless sudo answers the exact command
#[rt::test]
async fn the_operator_grant_without_passwordless_sudo_answers_the_exact_command() {
    let Harness { service, dir: _dir, .. } = harness(|ts| *ts.operator.borrow_mut() = None, |_| {});
    service.start().await;
    let problem = problem_of(service.set_operator().await);
    assert_eq!(problem.code, MachineProblemCode::TailscaleNotOperator);
    assert_eq!(problem.fix.as_deref(), Some("Run `sudo tailscale set --operator=orquester` once on this server."));
    service.stop().await;
}

/// previews: shared on the same port, gone when the port stops listening or the chat closes, never another app's
#[rt::test]
async fn previews_shared_on_the_same_port_gone_when_the_port_stops_listening_or_the_chat_closes_never_another_apps() {
    let other = "http://127.0.0.1:3000";
    let Harness { world, service, dir: _dir } = harness(
        |ts| {
            ts.routes.borrow_mut().insert(3000, other.to_owned());
        },
        |deps| {
            deps.host_port_for = Some(Rc::new(|project_path, port| Box::pin(async move { Ok((project_path == "/ws/boxed").then_some(port + 40000)) })));
        },
    );
    let ts = &world.ts;
    *world.listening.borrow_mut() = IndexSet::from([47831, 3000, 5173, 5174, 6000, 45173]);
    world.only_v6.borrow_mut().insert(6000);
    service.start().await;

    let shared = service.share_preview(share_input(5173, Some("t1"))).await.unwrap();
    assert_eq!((shared.port, shared.url, shared.thread_id), (5173, format!("https://{NAME}:5173"), Some("t1".to_owned())));
    assert_eq!(ts.route(5173).as_deref(), Some("http://127.0.0.1:5173"));
    // A dev server listening on ::1 only is served there.
    service.share_preview(share_input(6000, None)).await.unwrap();
    assert_eq!(ts.route(6000).as_deref(), Some("http://[::1]:6000"));
    // A box project's port is shared through its host forward.
    let boxed = SharePreviewInput { project_path: Some("/ws/boxed".to_owned()), ..share_input(5173, Some("t3")) };
    assert_eq!(service.share_preview(boxed).await.unwrap().port, 45173);

    let taken = problem_of(service.share_preview(share_input(3000, Some("t1"))).await);
    assert_eq!(taken.code, MachineProblemCode::ServePortTaken);
    let silent = refusal_of(service.share_preview(share_input(4000, Some("t1"))).await);
    assert!(silent.message.contains("Nothing listens on port 4000"));
    assert_eq!(ts.route(3000).as_deref(), Some(other));
    assert_eq!(ports_of(&service.previews(Some("t1"))), [5173]);

    // Silent for one check (a restart) is fine; silent for two, the share goes.
    world.listening.borrow_mut().shift_remove(&5173);
    service.check().await.unwrap();
    assert!(ts.route(5173).is_some());
    let removed = world.next_event(|payload| !ports_of(&payload.previews).contains(&5173));
    service.check().await.unwrap();
    removed.await;
    assert!(ts.route(5173).is_none());

    // A route someone else replaced is forgotten, not removed.
    service.share_preview(share_input(5174, Some("t2"))).await.unwrap();
    ts.routes.borrow_mut().insert(5174, "http://127.0.0.1:9999".to_owned());
    service.check().await.unwrap();
    assert_eq!(ts.route(5174).as_deref(), Some("http://127.0.0.1:9999"));
    assert!(!ports_of(&service.previews(None)).contains(&5174));

    // The chat that shared it closes; its box port names the share too.
    assert!(service.stop_preview(5173, only_of("t3")).await.unwrap().is_empty());
    assert!(ts.route(45173).is_none());
    ts.routes.borrow_mut().shift_remove(&5174);
    service.share_preview(share_input(5174, Some("t4"))).await.unwrap();
    service.chat_closed("t4");
    service.check().await.unwrap();
    assert!(ts.route(5174).is_none());
    assert_eq!(ports_of(&service.previews(None)), [6000]);
    assert_eq!(refusal_of(service.stop_preview(6000, only_of("t1")).await).status, 404);
    service.stop().await;
}

/// turning the address off is refused while the routes cannot be read, instead of leaving one to be adopted again
#[rt::test]
async fn turning_the_address_off_is_refused_while_the_routes_cannot_be_read_instead_of_leaving_one_to_be_adopted_again() {
    let Harness { world, service, dir: _dir } = harness(|_| {}, |_| {});
    service.start().await;
    service.enable_https().await.unwrap();

    world.ts.stopped.set(true);
    let problem = problem_of(service.disable_https(DisableHttpsOptions { confirm: true }).await);
    assert_eq!(problem.code, MachineProblemCode::TailscaleUnavailable);

    world.ts.stopped.set(false);
    assert_eq!(service.disable_https(DisableHttpsOptions { confirm: true }).await.unwrap().serve_state, TailnetServeState::Off);
    service.check().await.unwrap();
    assert_eq!(service.https_status().await.unwrap().serve_state, TailnetServeState::Off);
    assert!(world.ts.ports().is_empty());
    service.stop().await;
}

/// a chat closed while the routes cannot be read: its preview's route goes with the next check that can
#[rt::test]
async fn a_chat_closed_while_the_routes_cannot_be_read_its_previews_route_goes_with_the_next_check_that_can() {
    let Harness { world, service, dir: _dir } = harness(|_| {}, |_| {});
    let ts = &world.ts;
    world.listening.borrow_mut().insert(5173);
    service.start().await;
    service.share_preview(share_input(5173, Some("t1"))).await.unwrap();

    ts.stopped.set(true);
    service.chat_closed("t1");
    service.check().await.unwrap();
    ts.stopped.set(false);
    service.check().await.unwrap();
    assert!(ts.route(5173).is_none());
    assert!(service.previews(None).is_empty());

    // Shared again before that check: a new share of its new chat.
    service.share_preview(share_input(5173, Some("t1"))).await.unwrap();
    ts.stopped.set(true);
    service.chat_closed("t1");
    service.check().await.unwrap();
    ts.stopped.set(false);
    service.share_preview(share_input(5173, Some("t2"))).await.unwrap();
    service.check().await.unwrap();
    assert!(ts.route(5173).is_some());
    assert_eq!(sharers(&service), [Some("t2".to_owned())]);

    // Shared again when nothing listens any more: the share fails, and the old one is announced gone.
    ts.stopped.set(true);
    service.chat_closed("t2");
    service.check().await.unwrap();
    ts.stopped.set(false);
    world.listening.borrow_mut().shift_remove(&5173);
    let refused = service.share_preview(share_input(5173, Some("t3"))).await.unwrap_err();
    assert!(refused.message().contains("Nothing listens on port 5173"), "{refused}");
    assert!(world.events.borrow().last().unwrap().previews.is_empty());
    service.stop().await;
}

/// a port several chats share stays served until the last one stopped sharing it or closed
#[rt::test]
async fn a_port_several_chats_share_stays_served_until_the_last_one_stopped_sharing_it_or_closed() {
    let Harness { world, service, dir: _dir } = harness(|_| {}, |_| {});
    let ts = &world.ts;
    world.listening.borrow_mut().insert(5173);
    service.start().await;
    service.share_preview(share_input(5173, Some("t1"))).await.unwrap();
    assert_eq!(service.share_preview(share_input(5173, Some("t2"))).await.unwrap().thread_id.as_deref(), Some("t2"));
    service.share_preview(share_input(5173, Some("t3"))).await.unwrap();
    let seen = service.previews(Some("t2"));
    assert_eq!((ports_of(&seen), seen[0].thread_id.as_deref()), (vec![5173], Some("t2")));

    service.chat_closed("t1");
    assert!(service.stop_preview(5173, only_of("t2")).await.unwrap().is_empty());
    assert!(ts.route(5173).is_some());
    assert_eq!(sharers(&service), [Some("t3".to_owned())]);

    // The owner shares it too, so the last chat's close leaves it.
    service.share_preview(share_input(5173, None)).await.unwrap();
    service.chat_closed("t3");
    service.check().await.unwrap();
    assert!(ts.route(5173).is_some());
    assert!(service.stop_preview(5173, StopPreviewOptions::default()).await.unwrap().is_empty());
    assert!(ts.route(5173).is_none());
    service.stop().await;
}
