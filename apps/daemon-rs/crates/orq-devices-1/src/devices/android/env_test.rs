//! Port of apps/daemon/src/devices/android/env.test.ts.
use super::*;

fn base(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
}

/// env: every tool home is inside the appdir; the adb port is private; daemon secrets are not passed
#[test]
fn every_tool_home_is_inside_the_appdir() {
    let layout = android_layout("/srv/app");
    assert_eq!(layout.state_file, "/srv/app/daemon/devices/hub.json");
    let env = build_android_env(
        &layout,
        &base(&[("PATH", "/usr/bin:/bin"), ("LANG", "C.UTF-8"), ("ORQUESTER_SECRET", "s"), ("ANTHROPIC_API_KEY", "k"), ("HOME", "/root")]),
        &AndroidEnvOptions { user: "orq".into(), node_path: "/opt/node/bin/node".into(), adb_port: 16123 },
    );
    assert_eq!(env.get("ORQUESTER_SECRET"), None);
    assert_eq!(env.get("ANTHROPIC_API_KEY"), None);
    assert_eq!(env["LANG"], "C.UTF-8");
    for (key, value) in [
        ("ANDROID_HOME", layout.sdk.as_str()),
        ("ANDROID_SDK_ROOT", &layout.sdk),
        ("ANDROID_AVD_HOME", &layout.avd),
        ("ANDROID_USER_HOME", &layout.android_user),
        ("ANDROID_EMULATOR_HOME", &layout.android_user),
        ("XDG_RUNTIME_DIR", &layout.runtime),
        ("TMPDIR", &layout.tmp),
        // The emulator's overlays and crashpad database: without it, /tmp/android-$USER.
        ("ANDROID_TMP", &layout.tmp),
        ("HOME", &layout.home),
        ("USER", "orq"),
        ("ANDROID_ADB_SERVER_PORT", "16123"),
        ("EXPO_DEVICE_HUB_STATE_DIR", &layout.hub_state),
        ("AGENT_DEVICE_STATE_DIR", &layout.agent_device_state),
        ("AGENT_DEVICE_HOME", &layout.agent_device_home),
        ("AGENT_DEVICE_CLAIMS_DIR", &layout.agent_device_claims),
        ("AGENT_DEVICE_DAEMON_IDLE_TIMEOUT_MS", "0"),
    ] {
        assert_eq!(env[key], value, "{key}");
        if key != "USER" && !key.ends_with("PORT") && !key.ends_with("_MS") {
            assert!(value.starts_with("/srv/app/"), "{key}");
        }
    }
    let sdk = &layout.sdk;
    assert_eq!(env["PATH"], format!("/opt/node/bin:{sdk}/platform-tools:{sdk}/emulator:{sdk}/cmdline-tools/latest/bin:/usr/bin:/bin"));
    assert_eq!(appdir_marker(&layout), ProcessMarker { key: "ANDROID_AVD_HOME".into(), value: layout.avd.clone() });
}

/// adb port: stable per appdir, different between appdirs, never the default 5037
#[test]
fn adb_port_is_stable_and_private() {
    // What the TS daemon derives for the live appdir: the two must share the adb server.
    let a = adb_server_port("/var/lib/orquester");
    assert_eq!(a, 18662);
    assert_ne!(adb_server_port("/var/lib/orquester/tmp/devices-local-it/app"), a);
    for dir in ["/a", "/b", "/c", "/var/lib/x"] {
        let port = adb_server_port(dir);
        assert!((16_000..20_000).contains(&port) && port != 5037);
    }
}

/// env: a box host's emulator keeps its overlays and crashpad database in the box layout's temp dir, not /tmp
#[test]
fn box_layout_keeps_its_own_temp_dir() {
    let layout = android_layout_at("/var/lib/orquester/devices");
    assert_eq!(layout.state_file, "/var/lib/orquester/devices/android-host.json");
    let env = build_android_env(
        &layout,
        &base(&[("PATH", "/usr/bin:/bin"), ("TMPDIR", "/tmp"), ("ANDROID_TMP", "/tmp/android-runner")]),
        &AndroidEnvOptions { user: "runner".into(), node_path: "/usr/bin/node".into(), adb_port: 16001 },
    );
    assert_eq!(env["ANDROID_TMP"], "/var/lib/orquester/devices/tmp");
    assert_eq!(env["TMPDIR"], "/var/lib/orquester/devices/tmp");
}
