//! Port of apps/daemon/src/devices/actions.ts: `device_action`, `device_install` and `open_device`'s `app` on a leased device
//! (devices spec §9).
//!
//! Every action kind maps onto agent-device (the table in the README), or onto the host's own `adb` / `simctl` (`DeviceHost::run`)
//! where agent-device lacks it or ends the session (`close_app`, `open_url`, `logs`, Android emulator rotation). A host that drives
//! devices itself answers first (`DeviceHost::perform_action`; `None` falls through).
//!
//! - Input actions run with `--settle`, so the result carries the snapshot diff.
//! - Coordinates: the agent and the action log speak device points (dp on Android); agent-device speaks pixels on Android (× the
//!   lease's `screen.scale`) and points on iOS.
//! - The action log's point for a ref tap is where agent-device says it tapped, else the ref's frame centre from the lease's last
//!   snapshot (kept per lease, cleared when refs expire).
//! - agent-device needs a session: iOS opens the foreground app (or Springboard) before its first action; a lost session
//!   (`SESSION_NOT_FOUND`) is reopened (Android: a bare `open`) and the action retried once. Another Orquester session still holding
//!   the device is stale (the service leases a device to one chat): it is closed and the call retried.
//! - `screenshot` returns the PNG, or a JPEG scaled to fit `DEVICE_SCREENSHOT_MAX_BASE64_CHARS`.
//! - Builds are streamed to the host (`upload_file`; an `.app` directory as `<name>.app.tar`, which a host extracts and answers the
//!   `.app` path of), then installed by `DeviceHost::install_app` or agent-device `install`.
use super::agent_device::{AgentDeviceClient, AgentDeviceTarget};
use async_trait::async_trait;
use orq_api_5::api_pkg::{DeviceActionInput, DevicePoint};
use orq_devices_1::devices::host::{DeviceActionImage, DeviceInstalledApp};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::json::{Map, Value};
use std::rc::Rc;

/// The host and its `ready` lease: what agent-device runs take too.
pub type DeviceActionContext = AgentDeviceTarget;

/// What the action log shows for it (the service adds actor, kind and `ok`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceActionLogFields {
    pub summary: String,
    pub point: Option<DevicePoint>,
    pub from: Option<DevicePoint>,
    pub to: Option<DevicePoint>,
    pub target: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceActionResult {
    pub log: DeviceActionLogFields,
    /// Compact text for the agent: the snapshot tree, the settle diff, the log lines.
    pub text: Option<String>,
    /// A screenshot (`screenshot`, or an action that returns one).
    pub image: Option<DeviceActionImage>,
    /// Extra JSON fields for the agent's result.
    pub details: Option<Map<String, Value>>,
}

/// The installed app (its bundle id / package, when it could be read) and a line about it: as a host's own install answers.
pub type DeviceInstallResult = DeviceInstalledApp;

/// What [`DeviceActionExecutor::restart_app`] restarted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceRestartedApp {
    /// Its bundle id / package.
    pub app_id: String,
}

/// TS's optional methods have a default that means "absent"; `restartApp`'s presence is [`Self::can_restart_app`]: an executor
/// overrides both.
#[async_trait(?Send)]
pub trait DeviceActionExecutor {
    /// Run one action. Rejects with a `DeviceError` written for the agent.
    async fn execute(&self, ctx: &DeviceActionContext, input: &DeviceActionInput, signal: &AbortSignal) -> rt::Result<DeviceActionResult>;
    /// Stream a build from THIS machine to the device's host (`DeviceHost::upload_file`; an `.app` directory archived on the way)
    /// and install it. `local_path` is a real path the service already checked lies inside the calling chat's project.
    async fn install(&self, ctx: &DeviceActionContext, local_path: &str, signal: &AbortSignal) -> rt::Result<DeviceInstallResult>;
    /// Launch an app (the `open_device` `app` argument).
    async fn launch(&self, ctx: &DeviceActionContext, app: &str, signal: &AbortSignal) -> rt::Result<()>;
    /// Whether the executor restarts apps (`actions.restartApp` is there).
    fn can_restart_app(&self) -> bool {
        false
    }
    /// The panel's Restart app: stop the app in front and launch it again (agent-device `open --relaunch`: iOS `simctl launch
    /// --terminate-running-process`, Android force-stop + start). Refuses `INVALID_ARGUMENT` when the home screen is in front. Only
    /// called when [`Self::can_restart_app`].
    async fn restart_app(&self, _ctx: &DeviceActionContext, _signal: &AbortSignal) -> rt::Result<DeviceRestartedApp> {
        Err(rt::Error::type_error("actions.restartApp is not a function"))
    }
    /// The lease ended: end its agent-device session (Android restores its keyboard) and forget its state. Never rejects.
    async fn end(&self, _ctx: &DeviceActionContext) {}
}

/// What [`create_device_action_executor`] needs.
#[derive(Clone)]
pub struct DeviceActionExecutorDeps {
    pub agent_device: Rc<dyn AgentDeviceClient>,
    pub logger: Rc<dyn Logger>,
}

/// The executor over agent-device and the hosts' own tools; it keeps each lease's refs and session state.
pub fn create_device_action_executor(deps: DeviceActionExecutorDeps) -> Rc<dyn DeviceActionExecutor> {
    todo!()
}
