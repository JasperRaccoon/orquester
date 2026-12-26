//! Port of apps/daemon/src/devices/hosts/box/simslim.ts: simslim on a Mac device host (devices phase 2 §2 goal 7), pure. The Orquester
//! slim profile, the argv of every simslim command the host runs, and parsers for their `--json` output (the shapes of simslim
//! 0.13.0's `output.go`, `verify.go` and `measure.go`).
//!
//! simslim writes per-simulator `launchctl disable` overrides so a simulator boots without ~170 background daemons it does not need
//! (~4x less memory). On a shut-down simulator of an iOS 18.5+ runtime it writes the overrides straight into the store `launchd_sim`
//! reads at start (no `launchctl` calls, no reboot), boots once and reads the state back. The overrides survive shutdowns, `simctl
//! rename` and `erase`, not `clone`.
//!
//! Device set: Orquester's simulators stay in the default set, namespaced by name (`orq-*`, see `simctl.rs`). simslim (`--set`) and
//! agent-device (`--ios-simulator-device-set`, `AGENT_DEVICE_IOS_SIMULATOR_DEVICE_SET`) can both use a custom set, but serve-sim (the
//! hub's iOS capture, expo-device-hub 0.19) cannot: its native module only opens `SimServiceContext.defaultDeviceSetWithError:` and its
//! `simctl io/list/launch` calls pass no `--set`, so a simulator in another set would never stream.
use orq_boxes_github_1::boxes::github::device_cache::{SIMSLIM_RELEASE, SIMSLIM_TOOL_PATH};
use rt::json::{self, Map, Value};
use rt::path::posix;
use rt::str16;

/// simslim's binary under a tools dir.
pub fn simslim_bin(tools_dir: &str) -> String {
    posix::join(&[tools_dir, SIMSLIM_TOOL_PATH])
}

/// Where a host writes [`ORQ_SLIM_PROFILE_JSON`] in the box.
pub fn simslim_profile_path(device_root: &str) -> String {
    posix::join(&[device_root, "simslim-profile.json"])
}

/// Orquester's slim profile (`simslim on --profile`): everything off except what agents commonly test in apps they build:
/// - `com.apple.apsd`: push notifications (`simctl push`, remote push registration);
/// - `com.apple.swcd`: universal links / associated domains (`simctl openurl https://…` deep links);
/// - `com.apple.assetsd`: the Photos library behind the photo picker (`simctl addmedia`, upload flows); its heavy sibling
///   `photoanalysisd` stays off.
///
/// StoreKit, App Store, iCloud, Siri, Spotlight, widgets and the rest stay off: they need an Apple account or Xcode StoreKit config
/// anyway, and cost the most memory. A chat that needs one can still `simslim enable` it on its device.
pub const ORQ_SLIM_PROFILE_JSON: &str = r#"{
  "name": "orquester",
  "description": "Orquester device hosts: agents build and test apps (push, universal links and the photo picker kept)",
  "except": [],
  "keep": [
    "com.apple.apsd",
    "com.apple.swcd",
    "com.apple.assetsd"
  ]
}
"#;

/// Slow CI Macs: simslim's whole boot-and-reconfigure deadline and each `launchctl` transition.
pub const SIMSLIM_ENV: &[(&str, &str)] = &[("SIMSLIM_BOOT_TIMEOUT", "15m"), ("SIMSLIM_SPAWN_TIMEOUT", "5m")];

/// The earliest runtime whose launchd overrides persist across reboots (simslim's gate).
const SIMSLIM_MIN_IOS: &str = "18.5";

fn major_minor(version: &str) -> (f64, f64) {
    let mut parts = version.split('.').map(rt::num::number).map(|part| if part.is_nan() { 0.0 } else { part });
    (parts.next().unwrap_or(0.0), parts.next().unwrap_or(0.0))
}

/// Whether simslim can slim a simulator of this iOS version persistently ("27.0", "18.4.1").
pub fn slimmable_ios(os_version: &str) -> bool {
    let (major, minor) = major_minor(os_version);
    let (min_major, min_minor) = major_minor(SIMSLIM_MIN_IOS);
    major > min_major || (major == min_major && minor >= min_minor)
}

/// The argument of [`simslim_on_args`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SimslimOnInput<'a> {
    pub udid: &'a str,
    pub profile_path: &'a str,
    pub preserve_boot_state: bool,
    pub no_reboot: bool,
}

/// `simslim on`: apply the profile. On a shut-down simulator it writes the overrides offline, boots it once and reads them back; with
/// `preserve_boot_state` it then shuts it down again (a pool simulator), without it the simulator is left booted (a lease's first
/// boot).
pub fn simslim_on_args(input: &SimslimOnInput<'_>) -> Vec<String> {
    let mut args = vec!["on", input.udid, "--profile", input.profile_path];
    args.extend(input.preserve_boot_state.then_some("--preserve-boot-state"));
    args.extend(input.no_reboot.then_some("--no-reboot"));
    args.into_iter().map(str::to_owned).collect()
}

/// `simslim verify --json`: a booted simulator's overrides against the profile (exit 1 on drift, JSON either way).
pub fn simslim_verify_args(udid: &str, profile_path: &str) -> Vec<String> {
    ["verify", udid, "--profile", profile_path, "--json"].map(str::to_owned).into()
}

/// `simslim top --json`: every booted simulator's footprint (all sets scanned) and their total.
pub fn simslim_top_args() -> Vec<String> {
    ["top", "--json"].map(str::to_owned).into()
}

/// `simslim measure --json`: one booted simulator's footprint.
pub fn simslim_measure_args(udid: &str) -> Vec<String> {
    ["measure", udid, "--json"].map(str::to_owned).into()
}

// Output

/// What the install script reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SimslimInstall {
    Installed { version: String },
    Unsupported { reason: String },
}

/// The install script's last line (`simslim 0.13.0` or `simslim-unsupported <why>`), or `None`.
pub fn parse_simslim_install(stdout: &str) -> Option<SimslimInstall> {
    let last = rt::re!(r"\r?\n").split(stdout).into_iter().map(str16::trim).rfind(|line| !line.is_empty()).unwrap_or_default();
    if let Some(unsupported) = rt::re!(r"^simslim-unsupported\s*(.*)$").exec(last) {
        let reason = Some(unsupported.str(1)).filter(|reason| !reason.is_empty()).unwrap_or("unsupported Mac");
        return Some(SimslimInstall::Unsupported { reason: reason.to_owned() });
    }
    rt::re!(r"^simslim (\S+)$").exec(last).map(|installed| SimslimInstall::Installed { version: installed.str(1).to_owned() })
}

/// Whether the installed version is the pinned one.
pub fn is_pinned_simslim(install: Option<&SimslimInstall>) -> bool {
    matches!(install, Some(SimslimInstall::Installed { version }) if version == SIMSLIM_RELEASE.version)
}

/// `Measurement` (`measure.go`): summed phys_footprint of a simulator's launchd tree.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SimslimMeasurement {
    pub processes: f64,
    pub bytes: f64,
    pub cpu: f64,
}

/// `VerifyResult` (`verify.go`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimslimVerify {
    pub udid: String,
    pub ok: bool,
    pub missing: Vec<String>,
    pub extra: Vec<String>,
}

/// `TopSim` (`output.go`): one booted simulator.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SimslimTopSim {
    pub udid: String,
    pub name: String,
    pub state: String,
    pub os_version: String,
    /// Managed labels disabled now (absent when it could not be read).
    pub managed_disabled: Option<f64>,
    pub managed_total: f64,
    pub memory: Option<SimslimMeasurement>,
}

/// `TopOutput` (`output.go`): every booted simulator and their summed footprint.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SimslimTop {
    pub sims: Vec<SimslimTopSim>,
    pub total_bytes: f64,
}

fn object(stdout: &str) -> Option<Map<String, Value>> {
    match json::parse(str16::trim(stdout)).ok()? {
        Value::Object(data) => Some(data),
        _ => None,
    }
}

fn text(entry: &Map<String, Value>, key: &str) -> Option<String> {
    entry.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn num(entry: &Map<String, Value>, key: &str) -> Option<f64> {
    entry.get(key).and_then(json::num).filter(|number| number.is_finite())
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn measurement_of(value: &Value) -> Option<SimslimMeasurement> {
    let entry = value.as_object()?;
    Some(SimslimMeasurement { bytes: num(entry, "bytes")?, processes: num(entry, "processes").unwrap_or(0.0), cpu: num(entry, "cpu").unwrap_or(0.0) })
}

/// `simslim verify --json`'s output; `None` when it is not one.
pub fn parse_simslim_verify(stdout: &str) -> Option<SimslimVerify> {
    let data = object(stdout)?;
    Some(SimslimVerify {
        ok: data.get("ok")?.as_bool()?,
        udid: text(&data, "udid").unwrap_or_default(),
        missing: strings(data.get("missing")),
        extra: strings(data.get("extra")),
    })
}

/// `simslim top --json`'s output; `None` when it is not one.
pub fn parse_simslim_top(stdout: &str) -> Option<SimslimTop> {
    let data = object(stdout)?;
    // Go marshals an empty slice of booted simulators as null.
    let listed = match data.get("sims") {
        None | Some(Value::Null) => &Vec::new(),
        Some(sims) => sims.as_array()?,
    };
    let sims: Vec<SimslimTopSim> = listed
        .iter()
        .filter_map(|raw| {
            let entry = raw.as_object()?;
            Some(SimslimTopSim {
                udid: text(entry, "udid")?,
                name: text(entry, "name").unwrap_or_default(),
                state: text(entry, "state").unwrap_or_else(|| "Unknown".to_owned()),
                os_version: text(entry, "osVersion").unwrap_or_default(),
                managed_disabled: num(entry, "managedDisabled"),
                managed_total: num(entry, "managedTotal").unwrap_or(0.0),
                memory: entry.get("memory").and_then(measurement_of),
            })
        })
        .collect();
    let summed = sims.iter().fold(0.0, |total, sim| total + sim.memory.map_or(0.0, |memory| memory.bytes));
    Some(SimslimTop { sims, total_bytes: num(&data, "totalBytes").unwrap_or(summed) })
}

/// A simulator `top` reads as slim: most managed daemons disabled (a profile keeps a few on).
pub fn is_slim(sim: &SimslimTopSim) -> bool {
    sim.managed_disabled.is_some_and(|disabled| sim.managed_total > 0.0 && disabled >= sim.managed_total / 2.0)
}

#[cfg(test)]
#[path = "simslim_test.rs"]
mod simslim_test;
