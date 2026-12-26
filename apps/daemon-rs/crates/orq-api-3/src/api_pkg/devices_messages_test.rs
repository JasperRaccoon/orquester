//! What `devices.test.ts` (ported in orq-api-agent-chat-13) does not pin: the refusals' texts and system images of either ABI.
use super::*;
use serde_json::json;

#[test]
fn settings_refusals_say_what_ts_says() {
    for (patch, message) in [
        (json!({"android": {"maxLocalDevices": 2.5}}), "`android.maxLocalDevices` must be a whole number."),
        (json!({"android": {"maxLocalDevices": 0}}), "`android.maxLocalDevices` must be between 1 and 32."),
        (json!({"ios": {"monthlyCapUsd": "x"}}), "`ios.monthlyCapUsd` must be a number."),
        (json!({"ios": {"size": " "}}), "`ios.size` must be a non-empty string."),
        (json!({"pool": {"provider": 3}}), "`pool.provider` must be a string or null."),
        (json!({"pool": {"placement": "x"}}), "`pool.placement` must be one of local-only, prefer-local, pool-only."),
        (json!({"android": {"profiles": [null, 1]}}), "`android.profiles`: null is not a android profile."),
        (json!({"android": {"profiles": [["pixel-9"]]}}), "`android.profiles`: pixel-9 is not a android profile."),
        (json!({"pool": {"minWarmHosts": []}}), "`pool.minWarmHosts` must be an object."),
        (json!({"research": {"vphoneHosts": {"a": {"enabled": 1}}}}), "`research.vphoneHosts.a.enabled` must be true or false."),
        (
            json!({"research": {"vphoneHosts": {"a": {"iphoneSource": "x"}}}}),
            "`research.vphoneHosts.a.iphoneSource` must be an absolute path on the Mac or an https:// URL, or null.",
        ),
        (json!({"android": []}), "`android` must be an object."),
    ] {
        assert_eq!(parse_devices_settings_patch(&patch).unwrap_err(), message, "{patch}");
    }
}

#[test]
fn a_system_image_takes_the_hosts_abi_only_when_it_names_one() {
    let arm = |image| android_system_image_for(image, AndroidAbi::Arm64V8a);
    assert_eq!(arm(None), "system-images;android-35;google_apis;arm64-v8a");
    for (image, expected) in [("x86_64", "x86_64"), ("a;b;mips", "a;b;mips"), (";x86_64", ";arm64-v8a")] {
        assert_eq!(arm(Some(image)), expected);
    }
}
