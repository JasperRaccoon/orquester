//! Port of apps/daemon/src/devices/hosts/box/simctl.ts: `xcrun simctl` on a Mac device host, pure. Reading its `list -j` output,
//! choosing the device type and runtime for a profile, naming Orquester's simulators, and the boot-frame heuristic.
use orq_api_5::api_pkg::{DevicePlatform, DeviceSummary};
use rt::json::{self, Map, Value};
use rt::num;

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

fn device_type_of(value: &Value) -> Option<SimDeviceType> {
    let entry = json::record(Some(value))?;
    let text = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(SimDeviceType { name: text("name")?, identifier: text("identifier")?, product_family: text("productFamily") })
}

/// Reads the catalog; fails only when the text is not JSON.
pub fn parse_sim_catalog(stdout: &str) -> rt::Result<SimCatalog> {
    let parsed = json::parse(stdout)?;
    let data = json::record(Some(&parsed));
    let list = |key: &str| data.and_then(|data| data.get(key)).and_then(Value::as_array).into_iter().flatten();
    let text = |entry: &Map<String, Value>, key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
    let runtimes = list("runtimes").filter_map(|raw| {
        let entry = json::record(Some(raw))?;
        let (identifier, version) = (text(entry, "identifier")?, text(entry, "version")?);
        Some(SimRuntime {
            name: text(entry, "name").unwrap_or_else(|| identifier.clone()),
            identifier,
            version,
            platform: text(entry, "platform"),
            is_available: Some(entry.get("isAvailable") != Some(&Value::Bool(false))),
            supported_device_types: entry.get("supportedDeviceTypes").and_then(Value::as_array).map(|types| types.iter().filter_map(device_type_of).collect()),
        })
    });
    Ok(SimCatalog { device_types: list("devicetypes").filter_map(device_type_of).collect(), runtimes: runtimes.collect() })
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

fn compare_versions(a: &str, b: &str) -> f64 {
    let parts = |version: &str| -> Vec<f64> { version.split('.').map(num::number).map(|part| if part.is_nan() { 0.0 } else { part }).collect() };
    let (x, y) = (parts(a), parts(b));
    let part = |list: &[f64], at: usize| list.get(at).copied().unwrap_or(0.0);
    (0..x.len().max(y.len())).map(|at| part(&x, at) - part(&y, at)).find(|diff| *diff != 0.0).unwrap_or(0.0)
}

/// The available iOS runtimes `keep` wants, the newest first.
fn newest_ios_runtimes(catalog: &SimCatalog, keep: impl Fn(&SimRuntime) -> bool) -> Vec<&SimRuntime> {
    let is_ios = |runtime: &SimRuntime| runtime.platform.as_deref() == Some("iOS") || runtime.identifier.contains(".iOS-");
    let mut runtimes: Vec<&SimRuntime> = catalog.runtimes.iter().filter(|runtime| runtime.is_available != Some(false) && is_ios(runtime) && keep(runtime)).collect();
    rt::sort::sort_by_num(&mut runtimes, |a, b| compare_versions(&b.version, &a.version));
    runtimes
}

fn target_of(device_type: &SimDeviceType, runtime: &SimRuntime) -> SimTarget {
    SimTarget {
        device_type_id: device_type.identifier.clone(),
        device_type_name: device_type.name.clone(),
        runtime_id: runtime.identifier.clone(),
        os_version: runtime.version.clone(),
        runtime_name: runtime.name.clone(),
    }
}

/// The device type and runtime a profile's simulator is created from: the newest available iOS runtime (or the newest matching
/// `pinned_runtime`, a version prefix like "26" or a runtime id) that supports one of `sim_device_types` (the profile's
/// `DeviceProfile::sim_device_types`), in the profile's order of preference. `None` when this Mac's Xcode has none of them.
pub fn pick_simulator_target(catalog: &SimCatalog, sim_device_types: Option<&[String]>, pinned_runtime: Option<&str>) -> Option<SimTarget> {
    let wanted = sim_device_types.filter(|wanted| !wanted.is_empty())?;
    let runtimes = newest_ios_runtimes(catalog, |runtime| {
        pinned_runtime.is_none_or(|pinned| runtime.identifier == pinned || runtime.version == pinned || runtime.version.starts_with(&format!("{pinned}.")))
    });
    runtimes.into_iter().find_map(|runtime| {
        // Older simctl JSON lacks `supportedDeviceTypes`: every listed type is then a candidate.
        let supported = runtime.supported_device_types.as_ref().unwrap_or(&catalog.device_types);
        wanted.iter().find_map(|name| supported.iter().find(|candidate| candidate.name == *name)).map(|device_type| target_of(device_type, runtime))
    })
}

/// The newest iPhone type of the newest iOS runtime (the runner warm-up's scratch simulator).
pub fn newest_iphone_target(catalog: &SimCatalog) -> Option<SimTarget> {
    let runtime = newest_ios_runtimes(catalog, |_| true).into_iter().next()?;
    let supported = runtime.supported_device_types.as_ref().unwrap_or(&catalog.device_types);
    supported.iter().rfind(|device_type| device_type.product_family.as_deref() == Some("iPhone")).map(|device_type| target_of(device_type, runtime))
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
    let parsed = json::parse(stdout)?;
    let by_runtime = json::record(Some(&parsed)).and_then(|data| json::record(data.get("devices")));
    let mut devices = Vec::new();
    for (runtime_id, list) in by_runtime.into_iter().flatten() {
        let Some(ios) = rt::re!(r"\.iOS-(\d+(?:-\d+)*)$").exec(runtime_id) else { continue };
        let os_version = ios.str(1).replace('-', ".");
        for raw in list.as_array().into_iter().flatten() {
            let Some(entry) = json::record(Some(raw)) else { continue };
            let text = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
            let (Some(udid), Some(name)) = (text("udid"), text("name")) else { continue };
            if entry.get("isAvailable") == Some(&Value::Bool(false)) {
                continue;
            }
            let state = text("state").unwrap_or_else(|| "Unknown".to_owned());
            devices.push(SimDevice { udid, name, state, runtime_id: runtime_id.clone(), os_version: os_version.clone() });
        }
    }
    Ok(devices)
}

/// A simulator as `list_devices` shows it (`None`: the warm-up and pool simulators are left out). `profile_of`: a lease's profile.
pub fn sim_device_summary(host_id: &str, device: &SimDevice, profile_of: impl Fn(&str) -> Option<String>) -> Option<DeviceSummary> {
    if device.name == WARM_SIM_NAME || is_pool_simulator(&device.name) {
        return None;
    }
    Some(DeviceSummary {
        key: format!("{host_id}/{}", device.udid),
        host_id: host_id.to_owned(),
        id: device.udid.clone(),
        platform: DevicePlatform::Ios,
        name: device.name.clone(),
        os_version: format!("iOS {}", device.os_version),
        profile: lease_id_of_simulator(&device.name).and_then(profile_of),
        booted: device.state == "Booted",
        lease_id: None,
    })
}

/// Whether a screenshot is the home screen rather than the boot logo. `bootstatus -b` returns while the Apple logo still shows (measured:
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

#[cfg(test)]
#[path = "simctl_test.rs"]
mod simctl_test;
