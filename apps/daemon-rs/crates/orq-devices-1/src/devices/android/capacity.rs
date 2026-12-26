//! Port of apps/daemon/src/devices/android/capacity.ts: how many emulators this machine may run (spikes §2 "Density"). Each
//! booted instance holds ≈3.0–3.2 GB of private RAM (snapshot RAM is not shared) and the host keeps 8 GB for itself; a device
//! that is streamed and driven costs 6–10 threads, so about one per 8 threads can be actively used at once.

const GB: f64 = 1024.0 * 1024.0 * 1024.0;
/// Kept free for the host itself.
pub const HOST_RESERVED_BYTES: f64 = 8.0 * GB;
/// One booted emulator.
pub const EMULATOR_BYTES: f64 = 3.2 * GB;
/// Threads one actively streamed and driven emulator uses.
pub const THREADS_PER_ACTIVE: i64 = 8;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CapacityInput {
    /// Settings → Devices `maxLocalDevices`.
    pub max_local_devices: i64,
    /// `MemAvailable` now, in bytes (`None`: unknown → the setting alone).
    pub mem_available_bytes: Option<i64>,
    /// Emulators of this host running now: their RAM is already out of `MemAvailable`.
    pub running: i64,
    /// Hardware threads.
    pub threads: i64,
    /// Kept free for the machine itself (absent: [`HOST_RESERVED_BYTES`]; a Linux box host keeps less).
    pub reserved_bytes: Option<f64>,
    /// One booted emulator (absent: [`EMULATOR_BYTES`]).
    pub emulator_bytes: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalCapacity {
    /// Booted devices it may run at once.
    pub total: i64,
    /// About how many of those can be streamed and driven at once without slowing each other down.
    pub active: i64,
}

/// The capacity from the settings, the free memory and the threads.
pub fn local_capacity(input: &CapacityInput) -> LocalCapacity {
    todo!()
}
