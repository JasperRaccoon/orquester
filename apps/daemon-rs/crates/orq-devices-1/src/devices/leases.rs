//! Port of apps/daemon/src/devices/leases.ts: lease and controller rules (devices spec §7), pure: every function takes records
//! and a clock and returns new records or a refusal, so the service's state changes are testable on their own.
//!
//! - One device ↔ at most one active lease; a chat holds at most `maxLeasesPerChat`.
//! - A new lease is `starting` with no device until the host booted one, then `ready`.
//! - The controller starts as whoever opened it; the user's first touch takes control; "Give back" returns it. While the user
//!   controls a device, agent input fails `DEVICE_CONTROLLED_BY_USER` (read-only actions still run).
//! - A lease ends by `close_device`, the panel's Release, its chat closing, or `leaseIdleMinutes` with no agent or viewer
//!   activity. A lost host makes its leases `lost` (the agent's next call answers `DEVICE_LOST`).
use super::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use super::host::DeviceBootResult;
use orq_api_5::api_pkg::{
    DeviceActionKind, DeviceActor, DeviceController, DeviceErrorCode, DeviceLeaseState, DeviceLeaseSummary, DevicePlatform, DeviceScreen, DeviceStreamInfo,
    DeviceStreamKind, device_key, is_active_device_lease, is_read_only_device_action,
};
use orq_config_3::config_pkg::{StoredDeviceLease, StoredDeviceLeaseScreen, StoredDeviceLeaseStream};
use rt::json::Map;

/// The limits [`check_acquire`] applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseLimits {
    /// `maxLeasesPerChat`.
    pub max_per_thread: i64,
}

/// Who asks for a lease, and on which device ([`check_acquire`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AcquireRequest<'a> {
    pub thread_id: &'a str,
    pub host_id: Option<&'a str>,
    pub device_id: Option<&'a str>,
}

/// Whether a stored lease still holds its device. A state from a newer build counts as holding it (fail closed).
pub fn is_live_lease(lease: &StoredDeviceLease) -> bool {
    DeviceLeaseState::from_name(&lease.state).is_none_or(is_active_device_lease)
}

/// `<hostId>/<deviceId>`, or `None` while the device is not assigned.
pub fn lease_key_of(lease: &StoredDeviceLease) -> Option<String> {
    lease.device_id.as_deref().filter(|id| !id.is_empty()).map(|id| device_key(&lease.host_id, id))
}

/// A stored lease as the wire shows it, or `None` when it names a platform this build does not know.
pub fn to_lease_summary(lease: &StoredDeviceLease) -> Option<DeviceLeaseSummary> {
    let platform = DevicePlatform::from_name(&lease.platform)?;
    let stream = lease.stream.as_ref().and_then(Option::as_ref);
    Some(DeviceLeaseSummary {
        id: lease.id.clone(),
        key: lease_key_of(lease),
        thread_id: lease.thread_id.clone(),
        host_id: lease.host_id.clone(),
        device_id: lease.device_id.clone(),
        platform,
        profile: lease.profile.clone(),
        name: lease.name.clone(),
        os_version: lease.os_version.clone(),
        // A newer build's state reads as `starting` (it still holds its device).
        state: DeviceLeaseState::from_name(&lease.state).unwrap_or(DeviceLeaseState::Starting),
        controller: DeviceController::from_name(&lease.controller).unwrap_or(DeviceController::Agent),
        opened_by: if lease.opened_by == "user" { DeviceActor::User } else { DeviceActor::Agent },
        screen: lease.screen.as_ref().and_then(Option::as_ref).map(|screen| DeviceScreen { width: screen.width, height: screen.height, scale: screen.scale }),
        stream: stream.and_then(|stream| DeviceStreamKind::from_name(&stream.kind).map(|kind| DeviceStreamInfo { kind, device_param: stream.device_param.clone() })),
        created_at: lease.created_at.clone(),
        last_used_at: lease.last_used_at.clone(),
        error: error_of(lease).map(str::to_owned),
        progress: None,
    })
}

/// The live leases of one chat, oldest first.
pub fn leases_of_thread<'a>(leases: &'a [StoredDeviceLease], thread_id: &str) -> Vec<&'a StoredDeviceLease> {
    let mut own: Vec<&StoredDeviceLease> = leases.iter().filter(|lease| lease.thread_id == thread_id && is_live_lease(lease)).collect();
    rt::sort::sort_by(&mut own, |a, b| rt::intl::locale_compare(&a.created_at, &b.created_at));
    own
}

/// The live lease on a device, if any.
pub fn lease_on_device<'a>(leases: &'a [StoredDeviceLease], host_id: &str, device_id: &str) -> Option<&'a StoredDeviceLease> {
    leases.iter().find(|lease| lease.host_id == host_id && lease.device_id.as_deref() == Some(device_id) && is_live_lease(lease))
}

/// How a lease is named in messages: "Pixel 9 (local/emulator-5554)".
pub fn describe_lease(lease: &StoredDeviceLease) -> String {
    let name = if lease.name.is_empty() { &lease.profile } else { &lease.name };
    match lease_key_of(lease) {
        Some(key) => format!("{name} ({key})"),
        None => format!("{name} (starting)"),
    }
}

/// `mine.map(describeLease).join(", ")`.
fn describe_all(leases: &[&StoredDeviceLease]) -> String {
    leases.iter().map(|lease| describe_lease(lease)).collect::<Vec<_>>().join(", ")
}

/// `lease.error`, when it says something.
fn error_of(lease: &StoredDeviceLease) -> Option<&str> {
    lease.error.as_ref().and_then(Option::as_deref).filter(|error| !error.is_empty())
}

/// Whether the chat may take one more lease, on a specific device when both ids are given. `None` when it may; otherwise the
/// refusal.
pub fn check_acquire(leases: &[StoredDeviceLease], request: AcquireRequest<'_>, limits: LeaseLimits) -> Option<DeviceError> {
    if let (Some(host_id), Some(device_id)) = (request.host_id, request.device_id)
        && let Some(holder) = lease_on_device(leases, host_id, device_id)
    {
        if holder.thread_id != request.thread_id {
            return Some(DeviceError::new(DeviceErrorCode::DeviceBusy, format!("{} is in use by another chat.", device_key(host_id, device_id))));
        }
        return None;
    }
    let mine = leases_of_thread(leases, request.thread_id);
    if mine.len() as i64 >= limits.max_per_thread {
        return Some(DeviceError::new(
            DeviceErrorCode::DeviceLeaseLimit,
            format!(
                "This chat already holds {} device{} (the limit is {}): {}. Close one with close_device first.",
                mine.len(),
                if mine.len() == 1 { "" } else { "s" },
                limits.max_per_thread,
                describe_all(&mine)
            ),
        ));
    }
    None
}

/// What [`new_lease`] records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewLease {
    pub id: String,
    pub thread_id: String,
    pub host_id: String,
    pub platform: DevicePlatform,
    pub profile: String,
    pub name: String,
    pub os_version: String,
    /// Who opened it, and its first controller.
    pub opened_by: DeviceController,
    pub now: String,
}

/// A new `starting` lease; its controller is whoever opened it.
pub fn new_lease(input: NewLease) -> StoredDeviceLease {
    StoredDeviceLease {
        id: input.id,
        thread_id: input.thread_id,
        host_id: input.host_id,
        device_id: None,
        platform: input.platform.as_str().to_owned(),
        profile: input.profile,
        name: input.name,
        os_version: input.os_version,
        state: DeviceLeaseState::Starting.as_str().to_owned(),
        controller: input.opened_by.as_str().to_owned(),
        opened_by: input.opened_by.as_str().to_owned(),
        created_at: input.now.clone(),
        last_used_at: input.now,
        error: None,
        screen: None,
        stream: None,
        extra: Map::new(),
        key_order: Default::default(),
    }
}

/// The host booted the lease's device: it is `ready`.
pub fn lease_booted(lease: &StoredDeviceLease, boot: &DeviceBootResult, now: &str) -> StoredDeviceLease {
    let mut next = lease.clone();
    next.error = None;
    next.note_keys();
    next.device_id = Some(boot.device_id.clone());
    if !boot.name.is_empty() {
        next.name = boot.name.clone();
    }
    if !boot.os_version.is_empty() {
        next.os_version = boot.os_version.clone();
    }
    next.state = DeviceLeaseState::Ready.as_str().to_owned();
    if let Some(screen) = boot.screen {
        next.screen = Some(Some(StoredDeviceLeaseScreen { width: screen.width, height: screen.height, scale: screen.scale, extra: Map::new() }));
    }
    next.stream = Some(Some(StoredDeviceLeaseStream { kind: boot.stream.kind.as_str().to_owned(), device_param: boot.stream.device_param.clone(), extra: Map::new() }));
    next.last_used_at = now.to_owned();
    next
}

/// Agent or viewer activity: the idle clock restarts.
pub fn touch_lease(lease: &StoredDeviceLease, now: &str) -> StoredDeviceLease {
    StoredDeviceLease { last_used_at: now.to_owned(), ..lease.clone() }
}

/// Hand control over (the panel's Take over / Give back).
pub fn with_controller(lease: &StoredDeviceLease, controller: DeviceController, now: &str) -> StoredDeviceLease {
    if lease.controller == controller.as_str() {
        return touch_lease(lease, now);
    }
    StoredDeviceLease { controller: controller.as_str().to_owned(), last_used_at: now.to_owned(), ..lease.clone() }
}

/// The user touched or typed on the device: they take control at once (spec §7).
pub fn user_input(lease: &StoredDeviceLease, now: &str) -> StoredDeviceLease {
    with_controller(lease, DeviceController::User, now)
}

/// Whether the agent may run `kind` on the lease now; `None` when it may.
pub fn check_agent_action(lease: &StoredDeviceLease, kind: DeviceActionKind) -> Option<DeviceError> {
    if lease.state == "lost" {
        let why = error_of(lease).map(|error| format!(" ({error})")).unwrap_or_default();
        return Some(DeviceError::new(DeviceErrorCode::DeviceLost, format!("{} is gone{why}. Call open_device again for a new one.", describe_lease(lease))));
    }
    if lease.state == "starting" || lease.device_id.is_none() {
        return Some(DeviceError::new(
            DeviceErrorCodeOrGeneric::Unavailable,
            format!("{} is still starting. Call list_devices to see when it is ready.", describe_lease(lease)),
        ));
    }
    if lease.state == "suspended" {
        return Some(DeviceError::new(
            DeviceErrorCodeOrGeneric::Unavailable,
            format!("{} is unreachable for now (its host's link dropped); it keeps running. Try again shortly.", describe_lease(lease)),
        ));
    }
    if lease.controller == "user" && !is_read_only_device_action(kind) {
        return Some(DeviceError::new(
            DeviceErrorCode::DeviceControlledByUser,
            "The user is controlling this device. Wait, or ask them to give control back. Read-only actions (snapshot, screenshot, logs) still work.",
        ));
    }
    None
}

/// The lease a tool's `device` handle names among the chat's own: its key or its lease id. With no handle, the chat's only live
/// lease (or its only lost one). Another chat's device reads as not leased (never confirmed).
pub fn resolve_lease_handle<'a>(leases: &'a [StoredDeviceLease], thread_id: &str, handle: Option<&str>) -> Result<&'a StoredDeviceLease, DeviceError> {
    let own: Vec<&StoredDeviceLease> = leases.iter().filter(|lease| lease.thread_id == thread_id && (is_live_lease(lease) || lease.state == "lost")).collect();
    let Some(handle) = handle.filter(|handle| !handle.is_empty()) else {
        let live: Vec<&StoredDeviceLease> = own.iter().copied().filter(|lease| is_live_lease(lease)).collect();
        return match (live.as_slice(), own.as_slice()) {
            ([only], _) => Ok(only),
            // Only a lost one left: it is the one meant (its use answers DEVICE_LOST).
            ([], [lost]) => Ok(lost),
            ([], _) => Err(DeviceError::new(DeviceErrorCode::DeviceNotLeased, "This chat has no device open. Call open_device first.")),
            _ => Err(DeviceError::new(
                DeviceErrorCodeOrGeneric::InvalidArgument,
                format!("This chat has {} devices open: name one with `device` ({}).", live.len(), describe_all(&live)),
            )),
        };
    };
    own.into_iter().find(|lease| lease.id == handle || lease_key_of(lease).as_deref() == Some(handle)).ok_or_else(|| {
        DeviceError::new(DeviceErrorCode::DeviceNotLeased, format!("{handle} is not one of this chat's devices. Call open_device (or list_devices to see yours)."))
    })
}

/// Leases with no agent or viewer activity for `idle_minutes`: live ones, and lost ones (kept that long so the agent's next call
/// can still say `DEVICE_LOST`).
pub fn idle_leases(leases: &[StoredDeviceLease], now_ms: i64, idle_minutes: i64) -> Vec<&StoredDeviceLease> {
    let cutoff = now_ms - idle_minutes * 60_000;
    leases.iter().filter(|lease| (is_live_lease(lease) || lease.state == "lost") && rt::date::parse_ms(&lease.last_used_at).is_some_and(|last| last < cutoff)).collect()
}

rt::string_enum! {
    /// How a host's link changed ([`host_leases_changed`]).
    pub enum HostLeaseChange {
        /// It is gone: every live lease on it is lost.
        Lost = "lost",
        /// Its link dropped; devices keep running.
        Suspended = "suspended",
        /// Back: suspended leases resume.
        Ready = "ready",
    }
}

/// A host's link changed: only the leases that changed, as they are now. `reason` is a lost lease's error.
pub fn host_leases_changed(leases: &[StoredDeviceLease], host_id: &str, change: HostLeaseChange, reason: Option<&str>) -> Vec<StoredDeviceLease> {
    let mut changed = Vec::new();
    for lease in leases {
        if lease.host_id != host_id || !is_live_lease(lease) {
            continue;
        }
        match change {
            HostLeaseChange::Lost => {
                changed.push(StoredDeviceLease { state: "lost".into(), error: Some(Some(reason.unwrap_or("Its host is gone.").to_owned())), ..lease.clone() });
            }
            HostLeaseChange::Suspended if lease.state == "ready" => changed.push(StoredDeviceLease { state: "suspended".into(), ..lease.clone() }),
            HostLeaseChange::Ready if lease.state == "suspended" => changed.push(StoredDeviceLease { state: "ready".into(), ..lease.clone() }),
            _ => {}
        }
    }
    changed
}

#[cfg(test)]
#[path = "leases_test.rs"]
mod leases_test;
