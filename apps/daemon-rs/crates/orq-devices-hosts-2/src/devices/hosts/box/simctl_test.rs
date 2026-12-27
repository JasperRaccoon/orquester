//! Port of apps/daemon/src/devices/hosts/box/simctl.test.ts.
use super::super::testing::FAKE_SIM_CATALOG;
use super::*;
use orq_api_5::api_pkg::device_profile;
use serde_json::json;

const IOS_26_2: &str = "com.apple.CoreSimulator.SimRuntime.iOS-26-2";

fn catalog() -> SimCatalog {
    parse_sim_catalog(&json::stringify(&*FAKE_SIM_CATALOG)).unwrap()
}

fn pick(catalog: &SimCatalog, profile: &str, pinned: Option<&str>) -> Option<SimTarget> {
    pick_simulator_target(catalog, device_profile(profile).unwrap().sim_device_types.as_deref(), pinned)
}

/// maps each iOS profile to a simctl device type on the newest runtime that has it
#[test]
fn maps_each_ios_profile_to_a_simctl_device_type_on_the_newest_runtime_that_has_it() {
    let catalog = catalog();
    let expected = SimTarget {
        device_type_id: "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro".into(),
        device_type_name: "iPhone 17 Pro".into(),
        runtime_id: "com.apple.CoreSimulator.SimRuntime.iOS-27-0".into(),
        os_version: "27.0".into(),
        runtime_name: "iOS 27.0".into(),
    };
    assert_eq!(pick(&catalog, "iphone-17-pro", None), Some(expected));
    // The M5 iPad is not in this Xcode: the profile's next choice is.
    assert_eq!(pick(&catalog, "ipad-pro-13", None).unwrap().device_type_name, "iPad Pro 13-inch (M4)");
    assert_eq!(pick(&catalog, "iphone-duo", None), None);
}

/// honours a pinned runtime and skips unavailable or non-iOS ones
#[test]
fn honours_a_pinned_runtime_and_skips_unavailable_or_non_ios_ones() {
    let catalog = catalog();
    assert_eq!(pick(&catalog, "iphone-17-pro", Some("26")).unwrap().runtime_id, IOS_26_2);
    // iPhone 17 Pro Max only exists on 27.0.
    assert_eq!(pick(&catalog, "iphone-17-pro-max", Some("26.2")), None);
    let types = &FAKE_SIM_CATALOG["devicetypes"];
    let odd = json!({
        "devicetypes": types,
        "runtimes": [
            { "identifier": "com.apple.CoreSimulator.SimRuntime.iOS-28-0", "version": "28.0", "platform": "iOS", "isAvailable": false, "supportedDeviceTypes": types },
            { "identifier": "com.apple.CoreSimulator.SimRuntime.watchOS-12-0", "version": "12.0", "platform": "watchOS", "isAvailable": true },
            // Old simctl JSON: no supportedDeviceTypes.
            { "identifier": IOS_26_2, "version": "26.2", "isAvailable": true }
        ]
    });
    let odd = parse_sim_catalog(&json::stringify(&odd)).unwrap();
    assert_eq!(pick(&odd, "iphone-17-pro", None).unwrap().runtime_id, IOS_26_2);
}

/// picks the newest iPhone for the runner warm-up
#[test]
fn picks_the_newest_iphone_for_the_runner_warm_up() {
    assert_eq!(newest_iphone_target(&catalog()).unwrap().device_type_name, "iPhone 17 Pro Max");
    assert_eq!(newest_iphone_target(&SimCatalog::default()), None);
}

/// reads devices and names lease simulators
#[test]
fn reads_devices_and_names_lease_simulators() {
    let listed = json!({
        "devices": {
            "com.apple.CoreSimulator.SimRuntime.iOS-27-0": [
                { "udid": "A", "name": "orq-L1", "state": "Booted", "isAvailable": true },
                { "udid": "B", "name": "orq-warm-runner", "state": "Booted", "isAvailable": true },
                { "udid": "C", "name": "Gone", "state": "Shutdown", "isAvailable": false }
            ],
            "com.apple.CoreSimulator.SimRuntime.watchOS-12-0": [{ "udid": "W", "name": "Watch", "state": "Shutdown", "isAvailable": true }]
        }
    });
    let devices = parse_sim_devices(&json::stringify(&listed)).unwrap();
    let read: Vec<(&str, &str)> = devices.iter().map(|device| (device.udid.as_str(), device.os_version.as_str())).collect();
    assert_eq!(read, [("A", "27.0"), ("B", "27.0")]);
    assert_eq!(lease_simulator_name("L1"), "orq-L1");
    assert_eq!(lease_id_of_simulator("orq-L1"), Some("L1"));
    assert_eq!(lease_id_of_simulator("orq-warm-runner"), None);
    assert_eq!(lease_id_of_simulator("iPhone 17"), None);
    let summary = sim_device_summary("box:m", &devices[0], |_| Some("iphone-17-pro".to_owned())).unwrap();
    assert_eq!(summary.key, "box:m/A");
    assert_eq!(summary.profile.as_deref(), Some("iphone-17-pro"));
    assert_eq!(summary.platform, DevicePlatform::Ios);
    assert!(summary.booted);
    assert_eq!(sim_device_summary("box:m", &devices[1], |_| None), None);
}
