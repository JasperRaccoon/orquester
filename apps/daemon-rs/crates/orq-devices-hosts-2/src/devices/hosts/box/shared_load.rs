//! Port of apps/daemon/src/devices/hosts/box/shared-load.ts: one machine, two device hosts (tailnet machines spec §4.4 item 2). An
//! Apple Silicon Mac runs iOS simulators (`host.rs`, `box:<boxId>`) and Android emulators (`android_host.rs`,
//! `box:<boxId>:android`) out of the same RAM and cores. Each host's capacity counts what the other holds now
//! ([`MachineDeviceLoad`], read synchronously from the other host through the factory), so placement and the service's capacity
//! re-check never fill the Mac twice over.

/// What one device host holds of its machine now: its active leases (booting ones too) and their memory budget.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MachineDeviceLoad {
    pub devices: i64,
    /// Memory those devices are budgeted (per-device budget × devices).
    pub bytes: f64,
}

pub const NO_LOAD: MachineDeviceLoad = MachineDeviceLoad { devices: 0, bytes: 0.0 };

/// Cores an iOS simulator takes from Android's CPU budget on the same Mac (slim ones idle near 20 %, a driven one near a core).
pub const IOS_SIM_CPUS: i64 = 1;
