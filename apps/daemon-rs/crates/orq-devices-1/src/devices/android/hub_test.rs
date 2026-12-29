//! Port of apps/daemon/src/devices/android/hub.test.ts.
use super::super::emulator::emulator_test::{Machine, proc_of};
use super::*;
use rt::http::{Server, create_server};

/// hub: Android streaming uses loopback and requires authentication
#[test]
fn streaming_uses_loopback_and_requires_authentication() {
    let args = hub_args(41234);
    for (flag, value) in [("--platform", "android"), ("--host", "127.0.0.1"), ("--port", "41234")] {
        assert_eq!(args[args.iter().position(|arg| arg == flag).unwrap() + 1], value);
    }
    for flag in ["--require-token", "--hide-sidebar", "--hide-boot-device"] {
        assert!(args.iter().any(|arg| arg == flag), "{flag}");
    }
}

/// hub: with the proxy's counts, recycle shortly after the last stream closed, never while one is open
#[test]
fn with_counts_recycle_after_the_last_stream_closed() {
    let now = 1_000_000;
    let base =
        RecycleInput { capture_children: 2, connections: 3, open_viewers: Some(0), last_viewer_left_at: Some(now - 15_000), last_viewer_at: Some(now - 20_000), idle_since: None, now };
    assert!(should_recycle(&base), "pooled HTTP connections do not count once the proxy reports");
    assert!(!should_recycle(&RecycleInput { open_viewers: Some(1), ..base }));
    assert!(!should_recycle(&RecycleInput { last_viewer_left_at: Some(now - 1_000), ..base }), "grace for a reconnect");
    assert!(!should_recycle(&RecycleInput { last_viewer_left_at: None, ..base }), "never watched since the hub started");
    assert!(!should_recycle(&RecycleInput { capture_children: 0, ..base }));
}

/// hub: without counts, recycle capture sessions only after a full idle minute with no viewer
#[test]
fn without_counts_recycle_after_an_idle_minute() {
    let now = 1_000_000;
    let base = RecycleInput { capture_children: 2, connections: 0, open_viewers: None, last_viewer_left_at: None, last_viewer_at: None, idle_since: Some(now - 60_000), now };
    assert!(should_recycle(&base));
    assert!(!should_recycle(&RecycleInput { capture_children: 0, ..base }), "nothing to recycle");
    assert!(!should_recycle(&RecycleInput { connections: 1, ..base }), "a viewer is connected");
    assert!(!should_recycle(&RecycleInput { idle_since: Some(now - 1_000), ..base }), "not idle long enough");
    assert!(!should_recycle(&RecycleInput { idle_since: None, ..base }));
    assert!(!should_recycle(&RecycleInput { last_viewer_at: Some(now - 5_000), ..base }), "the service saw a viewer");
}

/// Rust only (TS covers it in `integration.it.ts`, with the real hub): start, reattach and stop, over a hub that is a few lines
/// of JavaScript run through the real launcher.
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn starts_reattaches_and_stops_a_hub() {
    let dir = rt::testing::temp_dir("orq-hub-");
    let cli = dir.write(
        "cli.mjs",
        r#"import { createServer } from "node:http"; import { writeFileSync } from "node:fs";
const port = Number(process.argv[process.argv.indexOf("--port") + 1]);
console.log("open http://127.0.0.1/?token=s3cret");
createServer((q, s) => s.end(q.url)).listen(port, "127.0.0.1", () => writeFileSync(`${process.env.STATE}/server-${port}.json`, JSON.stringify({ pid: process.pid, token: "s3cret" })));"#,
    );
    let persisted: Rc<RefCell<Vec<Option<HubRecord>>>> = Rc::default();
    let statuses = Rc::new(Cell::new(0));
    let home = dir.path().to_owned();
    let deps = HubDeps {
        node_path: rt::process::node_path(),
        cli: Rc::new(move || Some(cli.clone())),
        env: [("HOME", &home), ("STATE", &home), ("ORQ_HUB_TEST", &home)].map(|(key, value)| (key.to_owned(), value.clone())).into_iter().collect(),
        hub_state_dir: home.clone(),
        log_path: dir.join("hub.log"),
        marker: ProcessMarker { key: "ORQ_HUB_TEST".into(), value: home },
        persist: Rc::new({
            let persisted = persisted.clone();
            move |record| {
                persisted.borrow_mut().push(record);
                Box::pin(async { Ok(()) })
            }
        }),
        on_change: Rc::new({
            let statuses = statuses.clone();
            move || statuses.set(statuses.get() + 1)
        }),
        logger: rt::console::silent(),
        executor: None,
        launcher: None,
        endpoint: None,
    };
    let hub = HubSupervisor::new(deps.clone());
    let (first, second) = (hub.start(), hub.start());
    assert_eq!(hub.status(), HubStatus::Stopped, "nothing runs on the caller's stack");
    first.await.unwrap();
    second.await.unwrap();
    let record = hub.current().unwrap();
    assert_eq!((hub.status(), hub.token().as_deref()), (HubStatus::Running, Some("s3cret")));
    assert_eq!(hub.origin(), Some(format!("http://127.0.0.1:{}", record.port)));
    assert_eq!(*persisted.borrow(), [Some(record.clone())], "the second start keeps the running hub");
    assert_eq!(statuses.get(), 2);
    hub.detach();
    let again = HubSupervisor::new(deps);
    assert!(!again.attach(HubRecord { pid: rt::process::pid(), ..record.clone() }).await.unwrap(), "another process");
    assert!(again.attach(record.clone()).await.unwrap());
    again.stop().await.unwrap();
    assert_eq!((again.status(), again.origin(), again.pid()), (HubStatus::Stopped, None, None));
    assert!(!is_process_alive(record.pid, None).await.unwrap());
    assert_eq!(persisted.borrow().last(), Some(&None));
    let log = rt::fs::read_file_to_string(&dir.join("hub.log")).await.unwrap();
    assert!(log.contains("token=<redacted>") && !log.contains("s3cret"), "{log}");
}

fn hub_deps(executor: Rc<Machine>, cli: impl Fn() -> Option<String> + 'static) -> HubDeps {
    HubDeps {
        node_path: "node".into(),
        cli: Rc::new(cli),
        env: Env::new(),
        hub_state_dir: "/state".into(),
        log_path: "/logs/hub.log".into(),
        marker: ProcessMarker { key: "ORQ_HUB_TEST".into(), value: "yes".into() },
        persist: Rc::new(|_| Box::pin(async { Ok(()) })),
        on_change: Rc::new(|| {}),
        logger: rt::console::silent(),
        executor: Some(executor),
        launcher: None,
        endpoint: None,
    }
}

/// A machine whose hubs answer at once and die on a signal (while the server lives); with `drops_after_spawn`, its processes cannot
/// be read once a hub started.
async fn hub_machine(drops_after_spawn: &Rc<Cell<bool>>) -> (Rc<Machine>, Rc<HubSupervisor>, Server) {
    let server = create_server(|_, response| response.end_with("ok"));
    server.listen((0, "127.0.0.1")).await.unwrap();
    let origin = format!("http://127.0.0.1:{}", server.port());
    let (drops, spawned) = (drops_after_spawn.clone(), Cell::new(1000));
    let machine = Rc::new(Machine {
        on_spawn: Some(Box::new(move |machine, _| {
            let pid = spawned.get() + 1;
            spawned.set(pid);
            machine.procs.borrow_mut().push(proc_of(pid, "node", pid, 1, &[("ORQ_HUB_TEST", "yes")]));
            machine.files.borrow_mut().insert("/state/server-20001.json".into(), format!(r#"{{"pid":{pid},"token":"hub-token"}}"#));
            machine.unreachable.set(drops.get());
            pid
        })),
        ..Default::default()
    });
    let endpoint: Rc<dyn Fn(i64) -> LocalBoxFuture<'static, rt::Result<HubEndpoint>>> = Rc::new(move |_| {
        let origin = origin.clone();
        Box::pin(async move { Ok(HubEndpoint { origin, close: Rc::new(|| Box::pin(async { Ok(()) })) }) })
    });
    let hub = HubSupervisor::new(HubDeps { endpoint: Some(endpoint), ..hub_deps(machine.clone(), || Some("cli.mjs".into())) });
    (machine, hub, server)
}
fn running(machine: &Machine) -> Vec<i64> {
    machine.procs.borrow().iter().map(|proc| proc.stat.pid).collect()
}

/// hub: a check the machine did not answer keeps the running hub
#[rt::test]
async fn an_unanswered_check_keeps_the_running_hub() {
    let (machine, hub, _server) = hub_machine(&Rc::default()).await;
    hub.start().await.unwrap();
    machine.unreachable.set(true);
    tokio::time::pause();
    rt::time::advance(HUB_TICK_MS as u64).await;
    tokio::time::resume();
    assert!(hub.start().await.unwrap_err().message().contains("no answer"));
    assert_eq!(hub.status(), HubStatus::Running);
    machine.unreachable.set(false);
    hub.start().await.unwrap();
    assert_eq!(running(&machine), [1001]);
    hub.detach();
}

/// hub: a hub whose start could not be followed is stopped before another one starts
#[rt::test]
async fn a_hub_whose_start_could_not_be_followed_is_stopped_first() {
    let drops = Rc::new(Cell::new(true));
    let (machine, hub, _server) = hub_machine(&drops).await;
    assert!(hub.start().await.unwrap_err().message().contains("no answer"));
    assert_eq!(hub.status(), HubStatus::Failed);
    drops.set(false);
    machine.unreachable.set(false);
    hub.start().await.unwrap();
    assert_eq!(hub.status(), HubStatus::Running);
    assert_eq!(running(&machine), [1002]);
    hub.detach();
}

/// hub: a hub that started without telling its pid is stopped before another one starts
#[rt::test]
async fn a_hub_that_started_without_telling_its_pid_is_stopped_first() {
    let (machine, hub, _server) = hub_machine(&Rc::default()).await;
    machine.spawn_unanswered.set(true);
    assert!(hub.start().await.unwrap_err().message().contains("did not start"));
    assert_eq!(running(&machine), [1001]);
    machine.spawn_unanswered.set(false);
    hub.start().await.unwrap();
    assert_eq!(running(&machine), [1002]);
    hub.detach();
}

/// hub: a machine lost while the hub's token is read fails the reattach, and a later one keeps the hub
#[rt::test]
async fn a_machine_lost_while_the_token_is_read_fails_the_reattach() {
    let (machine, hub, _server) = hub_machine(&Rc::default()).await;
    hub.start().await.unwrap();
    let record = hub.current().unwrap();
    hub.forget().await.unwrap();
    machine.files_unreadable.set(true);
    assert!(hub.attach(record.clone()).await.unwrap_err().message().contains("no answer"));
    machine.files_unreadable.set(false);
    assert!(hub.attach(record).await.unwrap());
    assert_eq!(running(&machine), [1001]);
    hub.detach();
}

/// hub: a recorded hub that no longer answers is stopped before another one starts
#[rt::test]
async fn a_recorded_hub_that_no_longer_answers_is_stopped_first() {
    let (machine, hub, _server) = hub_machine(&Rc::default()).await;
    hub.start().await.unwrap();
    hub.forget().await.unwrap();
    let silent = HubRecord { pid: 1001, port: 20_002, started_at: "2026-01-01T00:00:00.000Z".into() };
    assert!(!hub.attach(silent).await.unwrap());
    hub.start().await.unwrap();
    assert_eq!(running(&machine), [1002]);
    hub.detach();
}

/// hub: a stop the machine did not answer ends as stopped, and the next start stops that hub first
#[rt::test]
async fn an_unanswered_stop_ends_as_stopped() {
    let (machine, hub, _server) = hub_machine(&Rc::default()).await;
    hub.start().await.unwrap();
    machine.unreachable.set(true);
    assert!(hub.stop().await.unwrap_err().message().contains("no answer"));
    assert_eq!(hub.status(), HubStatus::Stopped);
    machine.unreachable.set(false);
    hub.start().await.unwrap();
    assert_eq!(running(&machine), [1002]);
    hub.detach();
}

/// hub: each failed restart doubles the delay once, up to a minute
#[rt::test(paused)]
async fn each_failed_restart_doubles_the_delay_once() {
    rt::time::mock_now(0);
    let tries = Rc::new(RefCell::new(Vec::new()));
    let hub = HubSupervisor::new(hub_deps(Rc::default(), {
        let tries = tries.clone();
        move || {
            tries.borrow_mut().push(num::round_i64(now_ms() as f64 / 1000.0));
            None
        }
    }));
    assert!(hub.start().await.unwrap_err().message().contains("not installed"));
    rt::time::advance(130_000).await;
    hub.detach();
    assert_eq!(*tries.borrow(), [0, 5, 7, 11, 19, 35, 67, 127]);
}
