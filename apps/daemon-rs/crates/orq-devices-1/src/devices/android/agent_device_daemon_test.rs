//! Port of apps/daemon/src/devices/android/agent-device-daemon.test.ts.
use super::*;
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
