//! Port of apps/daemon/src/devices/android/agent-device-daemon.test.ts.
use super::super::exec::ExecResult;
use super::*;
use rt::Deferred;
use serde_json::json;

/// agent-device: daemon.json → loopback endpoint; the --config file holds the base URL and token
#[test]
fn daemon_json_gives_the_loopback_endpoint_and_config_file() {
    let endpoint = parse_daemon_info(&json!({ "pid": 1, "httpPort": 43210, "token": "t0k", "version": "0.21.31" }).to_string()).unwrap();
    assert_eq!(endpoint, AgentDeviceEndpoint { base_url: "http://127.0.0.1:43210".into(), token: "t0k".into() });
    assert_eq!(rt::json::parse(&agent_device_config(&endpoint)).unwrap(), json!({ "daemonBaseUrl": "http://127.0.0.1:43210", "daemonAuthToken": "t0k" }));
    assert_eq!(parse_daemon_info(&json!({ "port": 1, "token": "x" }).to_string()), None);
    assert_eq!(parse_daemon_info(&json!({ "httpPort": 1, "token": "" }).to_string()), None);
    assert_eq!(parse_daemon_info("{"), None);
}

/// A daemon whose start command goes on until `answer`.
struct Starting {
    daemon: Rc<AgentDeviceDaemon>,
    calls: Rc<RefCell<Vec<String>>>,
    start: Promise<rt::Result<()>>,
    answer: Deferred<()>,
    _dir: rt::testing::TempDir,
}
async fn starting_daemon() -> Starting {
    let dir = rt::testing::temp_dir("orq-agent-device-");
    let calls: Rc<RefCell<Vec<String>>> = Rc::default();
    let (asked, answer) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (called, reached, answered) = (calls.clone(), asked.clone(), answer.promise());
    let daemon = AgentDeviceDaemon::new(AgentDeviceDaemonDeps {
        exec: Rc::new(move |_, args, _| {
            let (called, reached, answered) = (called.clone(), reached.clone(), answered.clone());
            Box::pin(async move {
                called.borrow_mut().push(args[1].clone());
                if args[1] == "devices" {
                    reached.resolve(());
                    answered.await;
                    called.borrow_mut().push("started".into());
                }
                Ok(ExecResult::default())
            })
        }),
        node_path: "node".into(),
        entry: Rc::new(|| Some("agent-device.mjs".into())),
        env: Env::default(),
        state_dir: dir.join("state"),
        config_path: dir.join("config.json"),
        logger: rt::console::silent(),
        executor: None,
        endpoint: None,
    });
    let start = daemon.ensure(None);
    asked.promise().await;
    Starting { daemon, calls, start, answer, _dir: dir }
}

/// agent-device: a stop during a start stops the daemon once that start ended
#[rt::test]
async fn a_stop_during_a_start_stops_the_daemon_once_that_start_ended() {
    let Starting { daemon, calls, start, answer, _dir } = starting_daemon().await;
    let stopping = rt::spawn(async move { daemon.stop().await });
    answer.resolve(());
    assert!(start.await.unwrap_err().message().contains("did not start"));
    stopping.await.unwrap();
    assert_eq!(*calls.borrow(), ["devices", "started", "daemon"]);
}

/// agent-device: a shutdown during a start does not wait for it
#[rt::test]
async fn a_shutdown_during_a_start_does_not_wait_for_it() {
    let Starting { daemon, calls, start, answer, _dir } = starting_daemon().await;
    daemon.close().await.unwrap();
    assert_eq!(*calls.borrow(), ["devices"]);
    answer.resolve(());
    assert!(start.await.is_err());
}
