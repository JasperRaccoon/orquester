//! Port of the first test of packages/config/src/devices.test.ts, the path helpers: the others are in `orq-config-2`.
use super::*;

/// device paths live under the daemon appdir
#[test]
fn device_paths_live_under_the_daemon_appdir() {
    assert_eq!(devices_dir("/a"), "/a/daemon/devices");
    assert_eq!(devices_tools_dir("/a"), "/a/daemon/devices/tools");
    assert_eq!(android_sdk_dir("/a"), "/a/daemon/devices/android-sdk");
    assert_eq!(android_avd_dir("/a"), "/a/daemon/devices/avd");
    assert_eq!(devices_runtime_dir("/a"), "/a/daemon/devices/runtime");
    assert_eq!(devices_hub_state_path("/a"), "/a/daemon/devices/hub.json");
    assert_eq!(device_screenshots_dir("/a"), "/a/daemon/devices/screenshots");
    assert_eq!(devices_settings_path("/a/"), "/a/daemon/devices.json");
    assert_eq!(device_leases_path("/a"), "/a/daemon/device-leases.json");
    assert_eq!(device_pool_path("/a"), "/a/daemon/device-pool.json");
}
