//! Port of apps/daemon/src/devices/android/avd-config.test.ts.
use super::*;
use orq_api_5::api_pkg::device_profile;

/// What avdmanager 22 writes for pixel_fold (abridged), placeholders included.
const FOLD: &str = "PlayStore.enabled=no
avd.id=<build>
avd.name=<build>
disk.dataPartition.path=<temp>
disk.dataPartition.size=10G
hw.audioInput=yes
hw.camera.back=emulated
hw.cpu.ncore=4
hw.displayRegion.0.1.height=2092
hw.displayRegion.0.1.width=1080
hw.displayRegion.0.1.xOffset=-1
hw.displayRegion.0.2.width=0
hw.gpu.enabled=no
hw.gpu.mode=auto
hw.keyboard=no
hw.lcd.density=420
hw.lcd.height=1840
hw.lcd.width=2208
hw.ramSize=2G
hw.sensor.hinge.areas=1080-0-0-1840
hw.sensor.posture_list=1, 2, 3
image.sysdir.1=system-images/android-35/google_apis/x86_64/
";

fn patched(text: &str, profile: &str) -> String {
    patch_avd_config(text, PatchAvdOptions { name: &avd_name(profile), hardware: &AVD_HARDWARE[profile] })
}

/// config.ini: placeholders replaced, Orquester's hardware applied, other keys kept
#[test]
fn config_ini_placeholders_replaced_and_hardware_applied() {
    let text = patched(FOLD, "pixel-fold");
    let ini = parse_ini(&text);
    assert!(has_avd_placeholders(FOLD));
    assert!(!has_avd_placeholders(&text));
    assert_eq!(ini["avd.id"], "orq-pixel-fold");
    assert_eq!(ini["avd.name"], "orq-pixel-fold");
    assert!(!ini.contains_key("disk.dataPartition.path"));
    for (key, value) in [
        ("hw.ramSize", "2048"),
        ("hw.cpu.ncore", "2"),
        ("hw.gpu.enabled", "yes"),
        ("hw.gpu.mode", "swangle_indirect"),
        ("hw.audioInput", "no"),
        ("hw.audioOutput", "no"),
        ("hw.camera.back", "none"),
        ("hw.camera.front", "none"),
        ("hw.keyboard", "yes"),
        ("hw.lcd.width", "1104"),
        ("hw.lcd.height", "920"),
        ("hw.lcd.density", "210"),
        ("firstboot.bootFromDownloadableSnapshot", "no"),
    ] {
        assert_eq!(ini[key], value, "{key}");
    }
    assert_eq!(ini["image.sysdir.1"], "system-images/android-35/google_apis/x86_64/");
    assert_eq!(ini["hw.sensor.posture_list"], "1, 2, 3");
}

/// config.ini: a foldable's display regions and hinge scale with the framebuffer; unset values stay
#[test]
fn config_ini_foldable_geometry_scales() {
    let ini = parse_ini(&patched(FOLD, "pixel-fold"));
    assert_eq!(ini["hw.displayRegion.0.1.width"], "540");
    assert_eq!(ini["hw.displayRegion.0.1.height"], "1046");
    assert_eq!(ini["hw.displayRegion.0.1.xOffset"], "-1");
    assert_eq!(ini["hw.displayRegion.0.2.width"], "0");
    assert_eq!(ini["hw.sensor.hinge.areas"], "540-0-0-920");
}

/// config.ini: the Z Flip8's horizontal hinge keeps a 1 px height and moves to the new middle
#[test]
fn config_ini_flip_hinge_moves_to_the_new_middle() {
    let flip = "hw.lcd.width=1080\nhw.lcd.height=2636\nhw.lcd.density=480\nhw.sensor.hinge.areas=0-1318-1080-1\n";
    let ini = parse_ini(&patched(flip, "galaxy-z-flip8"));
    assert_eq!(ini["hw.sensor.hinge.areas"], "0-840-720-1");
    assert_eq!(ini["hw.lcd.height"], "1680");
}

/// hardware: every Android profile has a tuned framebuffer of its real aspect; names and screens
#[test]
fn hardware_keeps_every_profiles_aspect() {
    for id in ["pixel-9", "pixel-tablet", "pixel-fold", "galaxy-s26", "galaxy-s26-plus", "galaxy-s26-ultra", "galaxy-z-fold8", "galaxy-z-flip8"] {
        let profile = device_profile(id).expect(id);
        let hardware = avd_hardware(profile);
        assert_eq!(Some(&hardware.device), profile.avd_device.as_ref(), "{id}");
        assert!(hardware.width * hardware.height <= 1_250_000, "{id} stays near 720p");
    }
    let aspect = |hardware: &AvdHardware| hardware.height as f64 / hardware.width as f64;
    assert!((aspect(&AVD_HARDWARE["galaxy-s26"]) - 2340.0 / 1080.0).abs() < 0.01);
    assert!((aspect(&AVD_HARDWARE["galaxy-z-flip8"]) - 2520.0 / 1080.0).abs() < 0.01);
    assert_eq!(avd_name("galaxy-z-fold8"), "orq-galaxy-z-fold8");
    let p9 = &AVD_HARDWARE["pixel-9"];
    assert_eq!(avd_screen(p9), DeviceScreen { width: 411.0, height: 923.0, scale: 1.75 });
    // The real aspect and dp size: Pixel 9 1080×2424 @420, Pixel Tablet 2560×1600 @320 (landscape-native).
    let dp = |hardware: &AvdHardware| hardware.width as f64 / (hardware.density as f64 / 160.0);
    assert!((aspect(p9) - 2424.0 / 1080.0).abs() < 0.002);
    assert!((dp(p9) - 1080.0 / (420.0 / 160.0)).abs() < 1.0);
    let tablet = &AVD_HARDWARE["pixel-tablet"];
    assert_eq!(tablet.width as f64 / tablet.height as f64, 2560.0 / 1600.0);
    assert_eq!(dp(tablet), 2560.0 / 2.0);
    let unknown = DeviceProfile { id: "unknown".into(), avd_device: Some("pixel_7".into()), ..device_profile("pixel-9").unwrap().clone() };
    assert_eq!(avd_hardware(&unknown), AvdHardware { device: "pixel_7".into(), width: 720, height: 1280, density: 320 });
    assert_ne!(avd_config_hash("pixel-9", p9, "a"), avd_config_hash("pixel-9", &AvdHardware { density: 300, ..p9.clone() }, "a"));
}

/// The hash is in the names of artifacts TS daemons made: `node -e` over the same `JSON.stringify` gave this one.
#[test]
fn config_hash_is_the_ts_one() {
    assert_eq!(avd_config_hash("pixel-9", &AVD_HARDWARE["pixel-9"], "a"), "42088e644535e558");
}

/// cutout: the system image's pixel spec becomes dp (lengths only; arc flags and markers kept)
#[test]
fn cutout_spec_becomes_dp() {
    // Pixel 9's emulation overlay (real panel 1080 px @420): the hole centred at x 539.5, y 86.5, r 42.
    let dp = cutout_spec_in_dp("m 581.5,86.5 a 42,42 0 0 0 -84,0 42,42 0 0 0 84,0 z @left", 420.0);
    assert_eq!(dp.as_deref(), Some("m 221.524 32.952 a 16 16 0 0 0 -32 0 16 16 0 0 0 32 0 z @left @dp"));
    // At 720 px @280 (×1.75) the hole's centre is 205.5 dp × 1.75 ≈ 360 px: the middle of 720.
    assert!(((221.524_f64 - 16.0) * 1.75 - 360.0).abs() < 1.0);
    // Pixel Fold's large-arc flag 1 is kept.
    assert_eq!(
        cutout_spec_in_dp("M 505,61 a 35,35 0 1 0 70,0 35,35 0 1 0 -70,0 Z @left", 420.0).as_deref(),
        Some("M 192.381 23.238 a 13.333 13.333 0 1 0 26.667 0 13.333 13.333 0 1 0 -26.667 0 Z @left @dp")
    );
    assert_eq!(cutout_spec_in_dp("M 0,0 L 1,1 @dp", 420.0), None);
    assert_eq!(cutout_spec_in_dp("", 420.0), None);
}

/// cutout overlays: the dp cutout, its rect in dp and the fill; the enabled emulation overlays disabled
#[test]
fn cutout_overlays_plan() {
    let dp = "m 1 2 @left @dp";
    let overlay_list = "android\n[x] com.android.internal.emulation.pixel_9\n[ ] com.android.internal.emulation.pixel_8\n";
    // `cmd overlay lookup` may print the resource before the value.
    let rect = "@android:string/config_mainBuiltInDisplayCutoutRectApproximation -> m 420,0 h 42 z @left\n";
    let list = |items: &[&str]| items.iter().map(|item| item.to_string()).collect::<Vec<_>>();
    let cutout = "cmd overlay fabricate --target android --name OrqCutout android:string/config_mainBuiltInDisplayCutout 0x03 'm 1 2 @left @dp'";
    let plan = cutout_overlay_plan(CutoutOverlayInput { dp, rect, fill: "true\n", density: 420.0, overlay_list }).unwrap();
    assert_eq!(
        plan,
        CutoutOverlayPlan {
            fabricate: list(&[
                cutout,
                "cmd overlay fabricate --target android --name OrqCutoutRect android:string/config_mainBuiltInDisplayCutoutRectApproximation 0x03 'm 160 0 h 16 z @left @dp'",
                "cmd overlay fabricate --target android --name OrqCutoutFill android:bool/config_fillMainBuiltInDisplayCutout 0x12 0xffffffff",
            ]),
            disable: list(&["cmd overlay disable com.android.internal.emulation.pixel_9"]),
            enable: list(&["cmd overlay enable com.android.shell:OrqCutout", "cmd overlay enable com.android.shell:OrqCutoutRect", "cmd overlay enable com.android.shell:OrqCutoutFill"]),
        }
    );
    // No rect (or one already in dp), no fill, nothing to disable: the cutout alone.
    let plan = cutout_overlay_plan(CutoutOverlayInput { dp, rect: "m 1 2 @dp", fill: "false", density: 420.0, overlay_list: "" }).unwrap();
    assert_eq!(plan, CutoutOverlayPlan { fabricate: list(&[cutout]), disable: vec![], enable: list(&["cmd overlay enable com.android.shell:OrqCutout"]) });
    let refused = cutout_overlay_plan(CutoutOverlayInput { dp: "m 1 2 @left'x @dp", rect: "", fill: "", density: 420.0, overlay_list: "" });
    assert!(refused.unwrap_err().message().contains("unexpected cutout spec"));
}
