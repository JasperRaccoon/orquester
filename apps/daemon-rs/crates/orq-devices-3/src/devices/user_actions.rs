//! Port of apps/daemon/src/devices/user-actions.ts: the Device panel's buttons that are not hub input (`device_routes::user_action`):
//! rotate (Android emulators through the accelerometer, so the captured video turns too; iOS through agent-device's `orientation`),
//! restart the foreground app, switch the appearance, and power off.
//!
//! They are the user's: never refused because the agent holds control (the service hands control to the user before running one),
//! recorded in the action log with `actor: "user"`, failures included. `power_off` turns the device off and ends the lease, like the
//! panel's "Power off and release".
use super::action_log::DeviceActionDraft;
use orq_api_5::api_pkg::{DeviceActionEntry, DeviceActionKind, DeviceActor, DeviceLeaseSummary, DeviceUserActionRequest, DeviceUserActionResponse};
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::host::DeviceHost;
use orq_devices_2::devices::actions::DeviceActionExecutor;
use rt::LocalBoxFuture;
use rt::abort::AbortSignal;
use rt::console::Logger;
use std::rc::Rc;

/// A row a user action records: a [`DeviceActionDraft`] without its actor (the fields one sets).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserActionRow {
    pub kind: DeviceActionKind,
    pub summary: String,
    pub ok: bool,
    pub error: Option<String>,
}
impl UserActionRow {
    /// The row as `actor`'s draft.
    pub fn into_draft(self, actor: DeviceActor) -> DeviceActionDraft {
        DeviceActionDraft { error: self.error, ..DeviceActionDraft::new(actor, self.kind, self.summary, self.ok) }
    }
}

/// What a user action needs from the service.
#[derive(Clone)]
pub struct UserActionContext {
    /// The lease, already under the user's control.
    pub lease: StoredDeviceLease,
    /// Its host, or `None` when it is gone.
    pub host: Option<Rc<dyn DeviceHost>>,
    pub actions: Rc<dyn DeviceActionExecutor>,
    /// Append a row (the service adds `actor: "user"`).
    pub record: Rc<dyn Fn(UserActionRow) -> DeviceActionEntry>,
    /// Turn the device off and end the lease; the released summary.
    pub power_off: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<Option<DeviceLeaseSummary>>>>,
    /// The lease as the wire shows it now.
    pub summary: Rc<dyn Fn() -> Option<DeviceLeaseSummary>>,
    /// Only `error` is used.
    pub logger: Rc<dyn Logger>,
}

/// Run one user action on a lease the user now controls. Fails with a `DeviceError` for the owner.
pub async fn run_user_action(ctx: &UserActionContext, request: &DeviceUserActionRequest, signal: &AbortSignal) -> rt::Result<DeviceUserActionResponse> {
    todo!()
}
