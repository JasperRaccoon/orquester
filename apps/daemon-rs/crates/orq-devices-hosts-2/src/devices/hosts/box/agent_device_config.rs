//! Port of apps/daemon/src/devices/hosts/box/agent-device-config.ts: the agent-device `--config` file of a box device host, a JSON
//! object of agent-device flag keys (`daemonBaseUrl`, `daemonAuthToken`; agent-device 0.21 reads `--config`/`AGENT_DEVICE_CONFIG`
//! files with exactly the flags' camelCase names) pointing the daemon's CLI at the box's agent-device daemon through its
//! `forward_to_host` port. The file holds the daemon's token: 0600 in a 0700 dir, written atomically, never returned.
use orq_config_3::config_pkg::devices_dir;
pub use orq_devices_1::devices::android::agent_device_daemon::AgentDeviceEndpoint;
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::path::{dirname, join};
use serde_json::json;

/// `<appdir>/daemon/devices/hosts/<host>/agent-device.json` (`box:abc` → `box-abc`).
pub fn box_agent_device_config_path(app_dir: &str, host_id: &str) -> String {
    let host = rt::re!(r"[^A-Za-z0-9_-]", "g").replace(host_id, "-");
    join(&[&devices_dir(app_dir), "hosts", &host, "agent-device.json"])
}

/// The file's text.
pub fn agent_device_config_text(endpoint: &AgentDeviceEndpoint) -> String {
    let config = json!({ "daemonBaseUrl": endpoint.base_url, "daemonAuthToken": endpoint.token });
    format!("{}\n", rt::json::stringify_pretty(&config, 2))
}

/// Write (or keep, when unchanged) the config file; answers its path.
pub async fn write_agent_device_config(file: &str, endpoint: &AgentDeviceEndpoint) -> rt::Result<String> {
    let text = agent_device_config_text(endpoint);
    let dir = dirname(file);
    fs::mkdir(&dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
    fs::chmod(&dir, 0o700).await?;
    if fs::read_file_to_string(file).await.is_ok_and(|current| current == text) {
        fs::chmod(file, 0o600).await?;
        return Ok(file.to_owned());
    }
    let temporary = join(&[&dir, &format!(".agent-device-{}.tmp", rt::crypto::random_hex(6))]);
    let written = async {
        fs::write_file_with(&temporary, text, WriteFileOptions::new().mode(0o600).flag("wx")).await?;
        fs::rename(&temporary, file).await
    }
    .await;
    fs::rm(&temporary, RmOptions::FORCE).await?;
    written.map(|()| file.to_owned())
}

/// Remove it, if it is there.
pub async fn remove_agent_device_config(file: &str) -> rt::Result<()> {
    fs::rm(file, RmOptions::FORCE).await
}
