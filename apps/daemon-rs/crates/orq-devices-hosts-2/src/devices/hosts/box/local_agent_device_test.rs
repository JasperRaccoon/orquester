//! Port of apps/daemon/src/devices/hosts/box/local-agent-device.test.ts.
use super::*;
use rt::testing::temp_dir;

/// uses the pinned layout under devicesToolsDir once its install completed
#[rt::test]
async fn uses_the_pinned_layout_under_devices_tools_dir_once_its_install_completed() {
    let app_dir = temp_dir("orq-local-ad-");
    let dir = format!("daemon/devices/tools/agent-device@{}", *VERSION);
    let entry = format!("{dir}/node_modules/agent-device/bin/agent-device.mjs");
    let sentinel = format!("{dir}/.install-complete");
    app_dir.write(&entry, "");
    assert_eq!(local_agent_device_entry(app_dir.path(), None), None, "no sentinel: an interrupted install");
    app_dir.write(&sentinel, "0.0.1");
    assert_eq!(local_agent_device_entry(app_dir.path(), None), None, "another version's sentinel");
    app_dir.write(&sentinel, VERSION.as_str());
    let entry = app_dir.join(&entry);
    assert_eq!(local_agent_device_entry(app_dir.path(), None).as_ref(), Some(&entry));
    let input = EnsureLocalAgentDeviceInput { app_dir: app_dir.path().to_owned(), toolchain: None, signal: AbortSignal::never() };
    assert_eq!(ensure_local_agent_device(input).await.unwrap(), entry);
}
