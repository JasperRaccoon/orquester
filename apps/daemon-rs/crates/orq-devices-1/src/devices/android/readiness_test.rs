//! Port of apps/daemon/src/devices/android/readiness.test.ts.
use super::*;
use std::collections::HashMap;

fn tool(name: &str, version: &str, installed: bool) -> ToolProbe {
    ToolProbe { name: name.into(), version: version.into(), installed }
}
fn ready() -> ReadinessProbe {
    ReadinessProbe {
        kvm: KvmProbe::Direct,
        node_version: "v24.22.1".into(),
        ffmpeg: FfmpegProbe::Libx264,
        java: true,
        packages: SdkPackagesProbe { cmdline_tools: true, platform_tools: true, emulator: true, system_image: true },
        avds: vec![AvdProbe { profile: "pixel-9".into(), label: "Pixel 9".into(), created: true, ..Default::default() }],
        tools: vec![tool("expo-device-hub", "1", true), tool("agent-device", "2", true)],
        system_image: None,
    }
}
fn by_id(probe: &ReadinessProbe) -> HashMap<String, DeviceReadinessCheck> {
    evaluate_readiness(probe).into_iter().map(|check| (check.id.clone(), check)).collect()
}

/// readiness: everything installed is ready (golden snapshots are not a check; java only while installing)
#[test]
fn everything_installed_is_ready() {
    let checks = evaluate_readiness(&ready());
    assert!(checks.iter().all(|check| check.state == DeviceReadinessState::Ok));
    let mut ids: Vec<&str> = checks.iter().map(|check| check.id.as_str()).collect();
    ids.sort();
    let mut expected = ["kvm", "node", "ffmpeg", "android-sdk", "system-image", "avd:pixel-9", "tool:expo-device-hub", "tool:agent-device"];
    expected.sort();
    assert_eq!(ids, expected);
    assert!(evaluate_readiness(&ReadinessProbe { java: false, ..ready() }).iter().all(|check| check.state == DeviceReadinessState::Ok));
}

/// readiness: installable items carry their fix action; machine items do not
#[test]
fn installable_items_carry_their_fix_action() {
    let checks = by_id(&ReadinessProbe {
        kvm: KvmProbe::Denied { detail: "add the user to kvm".into() },
        node_version: "v20.1.0".into(),
        ffmpeg: FfmpegProbe::NoLibx264,
        java: false,
        packages: SdkPackagesProbe { cmdline_tools: false, platform_tools: true, emulator: false, system_image: false },
        avds: vec![AvdProbe { profile: "pixel-9".into(), label: "Pixel 9".into(), ..Default::default() }],
        tools: vec![tool("agent-device", "2", false)],
        ..ready()
    });
    assert_eq!(checks["kvm"].state, DeviceReadinessState::Error);
    assert_eq!(checks["kvm"].fix_action_id, None);
    assert_eq!(checks["node"].state, DeviceReadinessState::Error);
    assert_eq!(checks["ffmpeg"].state, DeviceReadinessState::Error);
    assert_eq!(checks["java"].state, DeviceReadinessState::Missing);
    assert_eq!(checks["java"].fix_action_id, None);
    for (id, action) in [
        ("android-sdk", "install-android-sdk"),
        ("system-image", "install-system-image"),
        ("avd:pixel-9", "create-avd:pixel-9"),
        ("tool:agent-device", "install-tool:agent-device"),
    ] {
        assert_eq!(checks[id].fix_action_id.as_deref(), Some(action));
    }
}

/// readiness: kvm through sg is usable; a missing /dev/kvm is an error
#[test]
fn kvm_through_sg_is_usable() {
    assert_eq!(by_id(&ReadinessProbe { kvm: KvmProbe::Sg, ..ready() })["kvm"].state, DeviceReadinessState::Ok);
    assert_eq!(by_id(&ReadinessProbe { kvm: KvmProbe::Missing, ..ready() })["kvm"].state, DeviceReadinessState::Error);
    assert_eq!(by_id(&ReadinessProbe { ffmpeg: FfmpegProbe::Missing, ..ready() })["ffmpeg"].state, DeviceReadinessState::Missing);
}

/// probe parsers: node major, ffmpeg encoders, /etc/group members
#[test]
fn probe_parsers() {
    assert_eq!(node_major("v22.3.0"), 22);
    assert_eq!(node_major("garbage"), 0);
    assert!(ffmpeg_has_libx264(" V....D libx264              libx264 H.264"));
    assert!(!ffmpeg_has_libx264(" V..... h264_vaapi"));
    let etc = "root:x:0:\nkvm:x:994:orquester,alice\ndocker:x:114:orquester\n";
    assert_eq!(group_members(etc, "kvm"), ["orquester", "alice"]);
    assert!(group_members(etc, "video").is_empty());
}
