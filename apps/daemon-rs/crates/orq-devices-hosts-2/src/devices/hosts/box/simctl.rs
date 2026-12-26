//! Port of apps/daemon/src/devices/hosts/box/simctl.ts: `xcrun simctl` on a Mac device host, pure. Reading its `list -j` output,
//! choosing the device type and runtime for a profile, naming Orquester's simulators, and the boot-frame heuristic.
use orq_api_5::api_pkg::DeviceSummary;

/// Every simulator Orquester creates is named with this prefix (a lease's is `orq-<leaseId>`).
pub const ORQ_SIM_PREFIX: &str = "orq-";
/// The scratch simulator that warms agent-device's XCTest runner.
pub const WARM_SIM_NAME: &str = "orq-warm-runner";
/// A pool simulator being made (created, slimmed): deleted as a leftover if the daemon stops meanwhile.
pub const POOL_PREP_SIM_PREFIX: &str = "orq-poolprep-";
/// A ready pool simulator: `orq-pool-<profileId>.<n>`, slim and shut down; renamed `orq-<leaseId>` when leased.
pub const POOL_SIM_PREFIX: &str = "orq-pool-";

/// `orq-<leaseId>`.
pub fn lease_simulator_name(lease_id: &str) -> String {
    format!("{ORQ_SIM_PREFIX}{lease_id}")
}

/// Whether a simulator is one of the pool's (ready or being made), not a lease's.
pub fn is_pool_simulator(name: &str) -> bool {
    name.starts_with(POOL_SIM_PREFIX) || name.starts_with(POOL_PREP_SIM_PREFIX)
}

/// The lease id an Orquester simulator was made for, or `None` (not ours, the warm-up one, or a pool one).
pub fn lease_id_of_simulator(name: &str) -> Option<&str> {
    let id = name.strip_prefix(ORQ_SIM_PREFIX)?;
    (name != WARM_SIM_NAME && !is_pool_simulator(name) && !id.is_empty()).then_some(id)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimDeviceType {
    pub name: String,
    pub identifier: String,
    pub product_family: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimRuntime {
    pub identifier: String,
    pub name: String,
    pub version: String,
    pub platform: Option<String>,
    /// Absent: available.
    pub is_available: Option<bool>,
    /// Older simctl JSON lacks it: every listed type is then a candidate.
    pub supported_device_types: Option<Vec<SimDeviceType>>,
}

/// `simctl list -j devicetypes runtimes`, narrowed to what is used.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimCatalog {
    pub device_types: Vec<SimDeviceType>,
    pub runtimes: Vec<SimRuntime>,
}

/// Reads the catalog; fails only when the text is not JSON.
pub fn parse_sim_catalog(stdout: &str) -> rt::Result<SimCatalog> {
    todo!()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimTarget {
    pub device_type_id: String,
    pub device_type_name: String,
    pub runtime_id: String,
    /// "26.2".
    pub os_version: String,
    /// "iOS 26.2".
    pub runtime_name: String,
}

/// The device type and runtime a profile's simulator is created from: the newest available iOS runtime (or the newest matching
/// `pinned_runtime`, a version prefix like "26" or a runtime id) that supports one of `sim_device_types` (the profile's
/// `DeviceProfile::sim_device_types`), in the profile's order of preference. `None` when this Mac's Xcode has none of them.
pub fn pick_simulator_target(catalog: &SimCatalog, sim_device_types: Option<&[String]>, pinned_runtime: Option<&str>) -> Option<SimTarget> {
    todo!()
}

/// The newest iPhone type of the newest iOS runtime (the runner warm-up's scratch simulator).
pub fn newest_iphone_target(catalog: &SimCatalog) -> Option<SimTarget> {
    todo!()
}

/// One simulator from `simctl list -j devices`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimDevice {
    pub udid: String,
    pub name: String,
    pub state: String,
    pub runtime_id: String,
    /// "26.2", from the runtime id (`…SimRuntime.iOS-26-2`).
    pub os_version: String,
}

/// iOS simulators from `simctl list -j devices` (unavailable ones left out); fails only when the text is not JSON.
pub fn parse_sim_devices(stdout: &str) -> rt::Result<Vec<SimDevice>> {
    todo!()
}

/// A simulator as `list_devices` shows it (`None`: the warm-up and pool simulators are left out). `profile_of`: a lease's profile.
pub fn sim_device_summary(host_id: &str, device: &SimDevice, profile_of: impl Fn(&str) -> Option<String>) -> Option<DeviceSummary> {
    todo!()
}

/// Whether a screenshot is the home screen rather than the boot logo. `bootstatus -b` returns while the Apple logo still shows (spike:
/// 31 s vs 37.7 s to the home screen). A PNG of the black logo screen is tens of KB; the wallpaper and icons of a rendered home screen
/// are well over a MB at the simulators' native sizes. A frame above this size counts as real.
pub const REAL_FRAME_MIN_PNG_BYTES: i64 = 300 * 1024;

/// See [`REAL_FRAME_MIN_PNG_BYTES`]; `NaN` (no size was read) is no frame.
pub fn is_real_frame(png_bytes: f64) -> bool {
    png_bytes.is_finite() && png_bytes >= REAL_FRAME_MIN_PNG_BYTES as f64
}

/// `/bin/sh -c` text (constant) that takes a screenshot of `$1` into `$2` and prints its size in bytes (the image itself never crosses
/// the box link).
pub const FRAME_SIZE_SCRIPT: &str = r#"xcrun simctl io "$1" screenshot --type=png "$2" > /dev/null 2>&1 || { echo 0; exit 0; }
wc -c < "$2" | tr -d ' '
rm -f "$2"
"#;
