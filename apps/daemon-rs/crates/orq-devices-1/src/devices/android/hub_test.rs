//! Port of apps/daemon/src/devices/android/hub.test.ts.
use super::*;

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
