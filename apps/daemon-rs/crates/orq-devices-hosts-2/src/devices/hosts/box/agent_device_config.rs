//! Port of apps/daemon/src/devices/hosts/box/agent-device-config.ts: the agent-device `--config` file of a box device host, a JSON
//! object of agent-device flag keys (`daemonBaseUrl`, `daemonAuthToken`; agent-device 0.21 reads `--config`/`AGENT_DEVICE_CONFIG`
//! files with exactly the flags' camelCase names) pointing the daemon's CLI at the box's agent-device daemon through its
//! `forward_to_host` port. The file holds the daemon's token: 0600 in a 0700 dir, written atomically, never returned.
use orq_config_3::config_pkg::devices_dir;
pub use orq_devices_1::devices::android::agent_device_daemon::AgentDeviceEndpoint;
use rt::path::join;

/// `<appdir>/daemon/devices/hosts/<host>/agent-device.json` (`box:abc` → `box-abc`).
pub fn box_agent_device_config_path(app_dir: &str, host_id: &str) -> String {
    let host = rt::re!(r"[^A-Za-z0-9_-]", "g").replace(host_id, "-");
    join(&[&devices_dir(app_dir), "hosts", &host, "agent-device.json"])
}

/// The file's text.
pub fn agent_device_config_text(endpoint: &AgentDeviceEndpoint) -> String {
    todo!()
}

/// Write (or keep, when unchanged) the config file; answers its path.
pub async fn write_agent_device_config(file: &str, endpoint: &AgentDeviceEndpoint) -> rt::Result<String> {
    todo!()
}

/// Remove it, if it is there.
pub async fn remove_agent_device_config(file: &str) -> rt::Result<()> {
    todo!()
}
