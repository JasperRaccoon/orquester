//! Port of apps/daemon/src/devices/leases.ts: lease and controller rules (devices spec §7), pure: every function takes records
//! and a clock and returns new records or a refusal, so the service's state changes are testable on their own.
//!
//! - One device ↔ at most one active lease; a chat holds at most `maxLeasesPerChat`.
//! - A new lease is `starting` with no device until the host booted one, then `ready`.
//! - The controller starts as whoever opened it; the user's first touch takes control; "Give back" returns it. While the user
//!   controls a device, agent input fails `DEVICE_CONTROLLED_BY_USER` (read-only actions still run).
//! - A lease ends by `close_device`, the panel's Release, its chat closing, or `leaseIdleMinutes` with no agent or viewer
//!   activity. A lost host makes its leases `lost` (the agent's next call answers `DEVICE_LOST`).
use super::errors::DeviceError;
use super::host::DeviceBootResult;
use orq_api_5::api_pkg::{DeviceActionKind, DeviceController, DeviceLeaseSummary, DevicePlatform};
use orq_config_3::config_pkg::StoredDeviceLease;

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
    todo!()
}

/// `<hostId>/<deviceId>`, or `None` while the device is not assigned.
pub fn lease_key_of(lease: &StoredDeviceLease) -> Option<String> {
    todo!()
}

/// A stored lease as the wire shows it, or `None` when it names a platform this build does not know.
pub fn to_lease_summary(lease: &StoredDeviceLease) -> Option<DeviceLeaseSummary> {
    todo!()
}

/// The live leases of one chat, oldest first.
pub fn leases_of_thread<'a>(leases: &'a [StoredDeviceLease], thread_id: &str) -> Vec<&'a StoredDeviceLease> {
    todo!()
}

/// The live lease on a device, if any.
pub fn lease_on_device<'a>(leases: &'a [StoredDeviceLease], host_id: &str, device_id: &str) -> Option<&'a StoredDeviceLease> {
    todo!()
}

/// How a lease is named in messages: "Pixel 9 (local/emulator-5554)".
pub fn describe_lease(lease: &StoredDeviceLease) -> String {
    todo!()
}

/// Whether the chat may take one more lease, on a specific device when both ids are given. `None` when it may; otherwise the
/// refusal.
pub fn check_acquire(leases: &[StoredDeviceLease], request: AcquireRequest<'_>, limits: LeaseLimits) -> Option<DeviceError> {
    todo!()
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
    todo!()
}

/// The host booted the lease's device: it is `ready`.
pub fn lease_booted(lease: &StoredDeviceLease, boot: &DeviceBootResult, now: &str) -> StoredDeviceLease {
    todo!()
}

/// Agent or viewer activity: the idle clock restarts.
pub fn touch_lease(lease: &StoredDeviceLease, now: &str) -> StoredDeviceLease {
    todo!()
}

/// Hand control over (the panel's Take over / Give back).
pub fn with_controller(lease: &StoredDeviceLease, controller: DeviceController, now: &str) -> StoredDeviceLease {
    todo!()
}

/// The user touched or typed on the device: they take control at once (spec §7).
pub fn user_input(lease: &StoredDeviceLease, now: &str) -> StoredDeviceLease {
    todo!()
}

/// Whether the agent may run `kind` on the lease now; `None` when it may.
pub fn check_agent_action(lease: &StoredDeviceLease, kind: DeviceActionKind) -> Option<DeviceError> {
    todo!()
}

/// The lease a tool's `device` handle names among the chat's own: its key or its lease id. With no handle, the chat's only live
/// lease (or its only lost one). Another chat's device reads as not leased (never confirmed).
pub fn resolve_lease_handle<'a>(leases: &'a [StoredDeviceLease], thread_id: &str, handle: Option<&str>) -> Result<&'a StoredDeviceLease, DeviceError> {
    todo!()
}

/// Leases with no agent or viewer activity for `idle_minutes`: live ones, and lost ones (kept that long so the agent's next call
/// can still say `DEVICE_LOST`).
pub fn idle_leases(leases: &[StoredDeviceLease], now_ms: i64, idle_minutes: i64) -> Vec<&StoredDeviceLease> {
    todo!()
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
    todo!()
}
