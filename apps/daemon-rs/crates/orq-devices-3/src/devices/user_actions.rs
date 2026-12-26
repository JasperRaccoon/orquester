//! Port of apps/daemon/src/devices/user-actions.ts: the Device panel's buttons that are not hub input (`device_routes::user_action`):
//! rotate (Android emulators through the accelerometer, so the captured video turns too; iOS through agent-device's `orientation`),
//! restart the foreground app, switch the appearance, and power off.
//!
//! They are the user's: never refused because the agent holds control (the service hands control to the user before running one),
//! recorded in the action log with `actor: "user"`, failures included. `power_off` turns the device off and ends the lease, like the
//! panel's "Power off and release".
use super::action_log::DeviceActionDraft;
use orq_api_5::api_pkg::{DeviceActionEntry, DeviceActionInput, DeviceActionKind, DeviceActor, DeviceLeaseSummary, DeviceUserActionKind, DeviceUserActionRequest, DeviceUserActionResponse};
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric, is_device_error};
use orq_devices_1::devices::host::DeviceHost;
use orq_devices_1::devices::leases::describe_lease;
use orq_devices_2::devices::actions::{DeviceActionContext, DeviceActionExecutor};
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

/// The action-log kind a user action is filed under (the log speaks [`DeviceActionKind`]s).
const fn log_kind(kind: DeviceUserActionKind) -> DeviceActionKind {
    match kind {
        DeviceUserActionKind::Rotate => DeviceActionKind::Rotate,
        DeviceUserActionKind::Appearance => DeviceActionKind::Appearance,
        DeviceUserActionKind::RestartApp => DeviceActionKind::OpenApp,
        DeviceUserActionKind::PowerOff => DeviceActionKind::Press,
    }
}

/// What the failure row says ("Restart app failed").
const fn failed(kind: DeviceUserActionKind) -> &'static str {
    match kind {
        DeviceUserActionKind::Rotate => "Rotate failed",
        DeviceUserActionKind::Appearance => "Appearance change failed",
        DeviceUserActionKind::RestartApp => "Restart app failed",
        DeviceUserActionKind::PowerOff => "Power off failed",
    }
}

fn unavailable(message: impl Into<String>) -> rt::Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, message).into()
}

/// Run an action on the device; the log row's summary.
async fn perform(ctx: &UserActionContext, target: &DeviceActionContext, request: &DeviceUserActionRequest, signal: &AbortSignal) -> rt::Result<String> {
    let input = match request {
        DeviceUserActionRequest::Rotate { orientation } => {
            DeviceActionInput { orientation: Some(*orientation), ..DeviceActionInput::new(DeviceActionKind::Rotate) }
        }
        DeviceUserActionRequest::Appearance { appearance } => {
            DeviceActionInput { appearance: Some(*appearance), ..DeviceActionInput::new(DeviceActionKind::Appearance) }
        }
        DeviceUserActionRequest::RestartApp | DeviceUserActionRequest::PowerOff => {
            if !ctx.actions.can_restart_app() {
                return Err(unavailable("This device cannot restart apps."));
            }
            let restarted = ctx.actions.restart_app(target, signal).await?;
            return Ok(format!("Restarted {}", restarted.app_id));
        }
    };
    Ok(ctx.actions.execute(target, &input, signal).await?.log.summary)
}

/// Run one user action on a lease the user now controls. Fails with a `DeviceError` for the owner.
pub async fn run_user_action(ctx: &UserActionContext, request: &DeviceUserActionRequest, signal: &AbortSignal) -> rt::Result<DeviceUserActionResponse> {
    let lease = &ctx.lease;
    let kind = log_kind(request.kind());
    let row = |summary: String, error: Option<String>| (ctx.record)(UserActionRow { kind, summary, ok: error.is_none(), error });
    if request.kind() == DeviceUserActionKind::PowerOff {
        // The row goes out (`devices.action`) before the lease ends and its log with it.
        let entry = row("Powered off and released the device".into(), None);
        let Some(released) = (ctx.power_off)().await? else {
            return Err(DeviceError::new(DeviceErrorCodeOrGeneric::DeviceNotLeased, "There is no such lease.").into());
        };
        return Ok(DeviceUserActionResponse { lease: released, entry });
    }
    let host = ctx.host.clone().filter(|_| lease.state != "lost");
    let Some(host) = host else {
        return Err(DeviceError::new(DeviceErrorCodeOrGeneric::DeviceLost, format!("{} is gone.", describe_lease(lease))).into());
    };
    if lease.state != "ready" || lease.device_id.is_none() {
        return Err(unavailable(format!("{} is not ready.", describe_lease(lease))));
    }
    let target = DeviceActionContext { host, lease: lease.clone() };
    let summary = match perform(ctx, &target, request, signal).await {
        Ok(summary) => summary,
        Err(error) => {
            let what = failed(request.kind());
            let refused = is_device_error(&error);
            let message = if refused { error.message().to_owned() } else { format!("{what}.") };
            row(what.into(), Some(message.clone()));
            if refused {
                return Err(error);
            }
            ctx.logger.error(&format!("[devices] {} on {} failed {}", request.kind(), describe_lease(lease), error.message()));
            return Err(unavailable(message));
        }
    };
    let entry = row(summary, None);
    let Some(current) = (ctx.summary)() else {
        return Err(DeviceError::new(DeviceErrorCodeOrGeneric::DeviceNotLeased, "The device was released meanwhile.").into());
    };
    Ok(DeviceUserActionResponse { lease: current, entry })
}

#[cfg(test)]
#[path = "user_actions_test.rs"]
mod user_actions_test;
