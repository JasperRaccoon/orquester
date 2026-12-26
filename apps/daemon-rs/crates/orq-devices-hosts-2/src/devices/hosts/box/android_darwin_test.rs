//! Port of apps/daemon/src/devices/hosts/box/android-darwin.test.ts.
use super::*;
use orq_api_5::api_pkg::{DeviceHostKind, device_profile};
use orq_devices_1::devices::android::readiness::{ReadinessProbe, SdkPackagesProbe, evaluate_readiness};
use orq_devices_2::devices::toolchain::android_sdk::profile_hash;
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::{HostGpu, HostGpuKind, box_gpu_modes, gpu_signature, host_render_problem, usable_host_gpu};

/// `MAC_ANDROID_PROBE_SCRIPT` on an M4 Max (macOS 26.2, Homebrew ffmpeg, no Java), the user redacted.
const M4_MAX: &str = "path=/Users/owner/.orquester/devices/android/ffmpeg/bin:/Users/owner/.local/bin:/opt/homebrew/bin:/usr/local/bin:/Users/owner/.nvm/versions/node/v22.21.1/bin:/usr/bin:/bin:/usr/sbin:/sbin
os=Darwin
arch=arm64
user=owner
node=/Users/owner/.nvm/versions/node/v22.21.1/bin/node
node_version=v22.21.1
npm=/Users/owner/.nvm/versions/node/v22.21.1/bin/npm
hvf=1
vm=0
chip=Apple M4 Max
cpus=14
mem_total_bytes=38654705664
mem_available_bytes=27725021184
ffmpeg_path=/opt/homebrew/bin/ffmpeg
ffmpeg=libx264
java=0
java_home=
unzip=1
disk_free_kb=482922216
";

const GIB: i64 = 1024 * 1024 * 1024;

fn readiness() -> ReadinessProbe {
    ReadinessProbe {
        kvm: KvmProbe::Direct,
        node_version: "v22.21.1".to_owned(),
        ffmpeg: FfmpegProbe::Libx264,
        java: true,
        packages: SdkPackagesProbe::default(),
        avds: Vec::new(),
        tools: Vec::new(),
        system_image: None,
    }
}

fn state_of(checks: &[DeviceReadinessCheck], id: &str) -> Option<DeviceReadinessState> {
    checks.iter().find(|check| check.id == id).map(|check| check.state)
}

/// reads the Mac's probe: Hypervisor.framework, its Metal GPU first for golden snapshots, the software modes after a failed host boot
#[test]
fn reads_the_macs_probe_hypervisor_framework_its_metal_gpu_first_for_golden_snapshots_the_software_modes_after_a_failed_host_boot() {
    let probe = parse_mac_android_probe(M4_MAX);
    assert_eq!(mac_android_blocker(&probe, "Studio"), None);
    assert_eq!(probe.cpus, 14);
    assert_eq!(probe.mem_total_bytes, Some(36 * GIB));
    assert_eq!(probe.mem_available_bytes, Some(27_725_021_184));
    assert_eq!(probe.disk_free_bytes, Some(482_922_216 * 1024));
    assert_eq!(probe.ffmpeg, FfmpegProbe::Libx264);
    assert!(!probe.java);
    assert_eq!(probe.kvm, KvmProbe::Direct);
    let gpu = usable_host_gpu(&probe.gpu).unwrap();
    assert_eq!(gpu, HostGpu { kind: HostGpuKind::Apple, detail: "Apple M4 Max (Metal)".to_owned(), env: Env::new() });
    let modes = |failed_on: Option<&str>, emulator: &str| box_gpu_modes(DeviceHostKind::Byo, Some(&gpu), failed_on, Some(emulator));
    assert_eq!(modes(None, "37.3.10"), ["host", "swangle_indirect", "swiftshader_indirect"]);
    let failed = gpu_signature(&gpu, Some("37.3.10"));
    assert_eq!(modes(Some(&failed), "37.3.10"), ["swangle_indirect", "swiftshader_indirect"]);
    // A newer emulator tries Metal again.
    assert_eq!(modes(Some(&failed), "37.4.1")[0], "host");
}

/// counts a -gpu host boot on the Mac's Metal GPU, and not its software modes
#[test]
fn counts_a_gpu_host_boot_on_the_macs_metal_gpu_and_not_its_software_modes() {
    // `dumpsys SurfaceFlinger` and the frame size of emulator 37.3.10 cold-booted on that M4 Max.
    let metal = " ------------RE GLES------------\nGLES: Google (Apple), Android Emulator OpenGL ES Translator (Apple M4 Max), OpenGL ES 3.0 (4.1 Metal - 90.5)\n";
    let swangle = " ------------RE GLES------------\nGLES: Google (Google Inc. (Google)), Android Emulator OpenGL ES Translator (ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (LLVM 10.0.0) (0x0000C0DE)), SwiftShader driver-5.0.0)), OpenGL ES 3.1 (OpenGL ES 3.1.0 (ANGLE 2.1.1 git hash: fbf66f49c7cc))\n";
    let home_screen = "777766\n";
    assert_eq!(host_render_problem(metal, home_screen), None);
    assert!(host_render_problem(swangle, home_screen).unwrap().contains("fell back to software rendering"));
}

/// refuses a virtual Mac, which has no Hypervisor.framework to give an emulator
#[test]
fn refuses_a_virtual_mac_which_has_no_hypervisor_framework_to_give_an_emulator() {
    let vm = parse_mac_android_probe(&M4_MAX.replace("hvf=1", "hvf=0").replace("vm=0", "vm=1"));
    assert!(mac_android_blocker(&vm, "Mac host (Blacksmith)").unwrap().contains("virtual Mac"));
    let checks = mac_android_checks(&evaluate_readiness(&readiness()), &vm);
    assert_eq!(state_of(&checks, "hvf"), Some(DeviceReadinessState::Error));
}

/// names Hypervisor.framework in its checklist and installs ffmpeg and Java itself
#[test]
fn names_hypervisor_framework_in_its_checklist_and_installs_ffmpeg_and_java_itself() {
    let shared = evaluate_readiness(&ReadinessProbe { ffmpeg: FfmpegProbe::Missing, java: false, ..readiness() });
    let checks = mac_android_checks(&shared, &parse_mac_android_probe(M4_MAX));
    assert_eq!(state_of(&checks, "kvm"), None);
    assert_eq!(state_of(&checks, "hvf"), Some(DeviceReadinessState::Ok));
    for id in ["ffmpeg", "java"] {
        let check = checks.iter().find(|check| check.id == id).unwrap();
        assert_eq!(check.state, DeviceReadinessState::Missing);
        assert!(check.fix_action_id.is_some(), "{id} is fixed by preparing the host");
    }
}

/// runs arm64-v8a images: a profile's AVD and golden identity differ from its x86_64 one
#[test]
fn runs_arm64_v8a_images_a_profiles_avd_and_golden_identity_differ_from_its_x86_64_one() {
    let pixel = device_profile("pixel-9").unwrap();
    let mac = mac_profile(pixel);
    assert_eq!(mac.system_image.as_deref(), Some("system-images;android-35;google_apis;arm64-v8a"));
    assert_ne!(profile_hash(&mac), profile_hash(pixel));
}

/// shares the Mac with its simulators: what they hold comes off the emulators' room
#[test]
fn shares_the_mac_with_its_simulators_what_they_hold_comes_off_the_emulators_room() {
    let with = |devices: i64, gib: i64| {
        mac_android_capacity(&MacAndroidCapacityInput {
            cpus: 14,
            host_bytes: Some(36 * GIB),
            mem_available_bytes: Some(30 * GIB),
            free_disk_bytes: Some(400 * GIB),
            running: 0,
            ios: MachineDeviceLoad { devices, bytes: (gib * GIB) as f64 },
        })
    };
    assert_eq!(with(0, 0), 6);
    // Three stock simulators leased (5 GiB budget each): the ceiling drops to 3, even before they show in free memory.
    assert_eq!(with(3, 15), 3);
    // A Mac full of simulators leaves no room.
    assert_eq!(with(8, 28), 0);
}
