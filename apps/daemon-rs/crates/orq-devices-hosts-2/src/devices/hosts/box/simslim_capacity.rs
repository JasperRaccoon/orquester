//! Port of apps/daemon/src/devices/hosts/box/simslim-capacity.ts: how many simulators a Mac device host may run at once (devices phase
//! 2 §2 goal 7): memory decides it. Every booted simulator costs its launchd tree (simslim `measure`/`top`: phys_footprint, what
//! decides swapping) plus what runs outside that tree for it (CoreSimulator's per-device services, serve-sim's capture, agent-device's
//! `xcodebuild` runner host process) and the app under test.
//!
//! - The ceiling: `(host RAM − reserve) / per-simulator budget` (24 GB host: 8 slim, 3 stock).
//! - Admission: `simslim top --json` now — what booted simulators really use (the owner's own ones on their Mac included) — leaves room
//!   for another budget.
//! - Settings → Devices `maxSimulatorsPerHost` caps both.
//! - On a Mac that runs Android emulators too, what they are budgeted comes off both (`other_bytes`).
//!
//! Boots stay one at a time per host whatever this says (`BoxDeviceHost`'s boot queue).
//!
//! Measured on a Blacksmith `macos-26` 6 vCPU / 24 GB runner (iOS 27.0, iPhone 17 Pro, 45 s after the home screen; `simslim measure`):
//! stock 2.4–2.6 GiB, ~270–290 processes, ~550 % CPU (still settling); slim 0.59–0.81 GiB, 80–90 processes, ~20 % CPU. Seven slim
//! simulators booted: their trees 5.4 GiB, no swap, 123 MB compressed, `memory_pressure` 86 % free; the 7th slim boot took 38 s (23 s
//! for the 3rd) — CPU, not memory, is the next limit, so the ceiling stays at 8.
use super::simslim::SimslimTop;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
/// Kept free for macOS itself, the hub, agent-device's daemon and orq-agent.
const MAC_HOST_RESERVED_BYTES: f64 = 8.0 * GIB;
/// A slim simulator's launchd tree after it settled (measured 0.59–0.81 GiB; 1.06 with the runner app).
const SLIM_SIM_BYTES: f64 = GIB;
/// A stock simulator's launchd tree (measured 2.4–2.6 GiB 45 s after boot and climbing; simslim README: 4.0 GB settled).
const STOCK_SIM_BYTES: f64 = 4.0 * GIB;
/// Per booted simulator outside its launchd tree, plus the app under test.
const PER_SIM_EXTRA_BYTES: f64 = GIB;

/// The argument of [`simulator_capacity`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SimCapacityInput<'a> {
    /// Settings → Devices `ios.maxSimulatorsPerHost`.
    pub setting_cap: i64,
    /// `hw.memsize`; `None`: unknown (the setting alone decides).
    pub host_bytes: Option<i64>,
    /// Simulators boot slim on this host.
    pub slim: bool,
    /// The latest `simslim top --json`; `None`: none yet.
    pub top: Option<&'a SimslimTop>,
    /// Leased simulators now (each booted, so counted in `top` too).
    pub leased: i64,
    /// What the machine's other devices are budgeted (a Mac's Android emulators); absent: none.
    pub other_bytes: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SimCapacity {
    /// Simulators this host may run at once (leased ones included).
    pub total: i64,
    /// The memory one more simulator is budgeted.
    pub per_sim_bytes: f64,
    /// The ceiling by host RAM; `None` when the RAM is unknown.
    pub by_memory: Option<i64>,
    /// More that fit now by `top`; `None` without a sample.
    pub room_now: Option<i64>,
}

/// The capacity by the setting, the host's RAM and what its simulators measure.
pub fn simulator_capacity(input: &SimCapacityInput<'_>) -> SimCapacity {
    todo!()
}
