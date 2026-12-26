//! Port of apps/daemon/src/devices/hosts/box/local-agent-device.ts: the agent-device CLI on this machine for box hosts. The actions
//! layer runs it here, with the host's 0600 `--config` pointing it at the box's agent-device daemon through the forwarded port.
//!
//! The device toolchain owns pinned installs (`toolchain/`): its `tool_bin` and `ensure_tool` are used when it has them. Until it can
//! install, the same layout is installed here (devices spec §5: `<devicesToolsDir>/agent-device@<version>`, npm into a staging dir
//! with this daemon's Node, `.install-complete` sentinel, renamed into place; `npm ci --ignore-scripts` from the shipped lockfile), so
//! the toolchain finds it later.
use orq_devices_2::devices::toolchain::DeviceToolchain;
use rt::Promise;
use rt::abort::AbortSignal;
use std::rc::Rc;

const INSTALL_TIMEOUT_MS: i64 = 10 * 60_000;

/// The installed pinned CLI's entry script (the toolchain's, or this layout's), or `None`.
pub fn local_agent_device_entry(app_dir: &str, toolchain: Option<&dyn DeviceToolchain>) -> Option<String> {
    todo!()
}

/// The argument of [`ensure_local_agent_device`].
#[derive(Clone)]
pub struct EnsureLocalAgentDeviceInput {
    pub app_dir: String,
    pub toolchain: Option<Rc<dyn DeviceToolchain>>,
    pub signal: AbortSignal,
}

/// Install the pinned CLI when missing (one install per appdir at a time, joined by later callers); answers its entry script.
pub fn ensure_local_agent_device(input: EnsureLocalAgentDeviceInput) -> Promise<rt::Result<String>> {
    todo!()
}
