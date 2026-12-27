//! Port of apps/daemon/src/devices/machine-access.ts: how devices read the machines registry (tailnet machines spec 2026-11-22 §4.1,
//! §4.4.5). The registry's [`DeviceMachineAccess`] is an optional dependency. With it, a paired machine's policy decides whether it is
//! a device host at all: a Hidden machine, or one with "Device simulators" off, is never prepared, listed, placed on or opened by id.
//! Without it (or for a box the registry does not know as a machine), the box's own "Use for device simulators" flag decides, as
//! before the registry existed. Rented boxes are always allowed.
use orq_api_5::api_pkg::{MachineCapability, box_machine_id};

/// The part of the registry devices use: TS picks `policyOfBox`, `allowsBox` and `onChange`, which is all of the port.
pub use orq_boxes_service_2::machines::ports::MachineAccessPort as DeviceMachineAccess;

/// Whether the owner's machine behind a BYO box runs devices now: the registry's policy when it knows the machine (visible and
/// "Device simulators" on), else the box record's `deviceHost` flag.
pub fn byo_runs_devices(box_id: &str, device_host_flag: Option<bool>, access: Option<&dyn DeviceMachineAccess>) -> bool {
    match access {
        Some(access) if access.policy_of_box(box_id).is_some() => access.allows_box(box_id, MachineCapability::Devices),
        _ => device_host_flag == Some(true),
    }
}

/// Whether agents and placement may use a box for devices (rentals always; a paired machine by its policy).
pub fn box_allows_devices(box_id: &str, access: Option<&dyn DeviceMachineAccess>) -> bool {
    access.is_none_or(|access| access.allows_box(box_id, MachineCapability::Devices))
}

/// The machine id of a paired box: the registry's (a `ts:` id once matched to a tailnet peer), else `box:<boxId>`. An error when that
/// is needed and `box_id` is no box id.
pub fn machine_id_of_box(box_id: &str, access: Option<&dyn DeviceMachineAccess>) -> rt::Result<String> {
    match access.and_then(|access| access.policy_of_box(box_id)) {
        Some(policy) => Ok(policy.machine_id),
        None => box_machine_id(box_id),
    }
}
