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
use super::simslim::{SimslimTop, is_slim};
use rt::num;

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

/// The per-simulator budget: the larger of the default tree size and what this host's booted simulators of the same kind (slim or
/// stock) measure on average, plus [`PER_SIM_EXTRA_BYTES`].
fn per_simulator_bytes(slim: bool, top: Option<&SimslimTop>) -> f64 {
    let base = if slim { SLIM_SIM_BYTES } else { STOCK_SIM_BYTES };
    let sims = top.map_or(&[][..], |top| &top.sims);
    let measured: Vec<f64> = sims.iter().filter(|sim| is_slim(sim) == slim).filter_map(|sim| sim.memory).map(|memory| memory.bytes).collect();
    let mean = if measured.is_empty() { 0.0 } else { measured.iter().fold(0.0, |a, b| a + b) / measured.len() as f64 };
    num::max(base, mean) + PER_SIM_EXTRA_BYTES
}

/// The capacity by the setting, the host's RAM and what its simulators measure.
pub fn simulator_capacity(input: &SimCapacityInput<'_>) -> SimCapacity {
    let per_sim_bytes = per_simulator_bytes(input.slim, input.top);
    let cap = input.setting_cap.max(0);
    let Some(host_bytes) = input.host_bytes.filter(|bytes| *bytes > 0) else {
        return SimCapacity { total: cap, per_sim_bytes, by_memory: None, room_now: None };
    };
    let usable = host_bytes as f64 - MAC_HOST_RESERVED_BYTES - num::max(0.0, input.other_bytes.unwrap_or(0.0));
    let fits = |bytes: f64| num::max(0.0, (bytes / per_sim_bytes).floor()) as i64;
    let by_memory = fits(usable);
    let mut total = cap.min(by_memory);
    let room_now = input.top.map(|top| {
        // Booted simulators use their measured tree plus the outside-the-tree share each.
        let in_use = top.total_bytes + top.sims.len() as f64 * PER_SIM_EXTRA_BYTES;
        fits(usable - in_use)
    });
    if let Some(room_now) = room_now {
        total = total.min(input.leased + room_now);
    }
    SimCapacity { total: total.max(0), per_sim_bytes, by_memory: Some(by_memory), room_now }
}

#[cfg(test)]
#[path = "simslim_capacity_test.rs"]
mod simslim_capacity_test;
