//! Port of apps/daemon/src/devices/hosts/box/android-remote.test.ts.
use super::*;
use indexmap::IndexMap;
use rt::fs;
use rt::process::{SIGTERM, SpawnOptions, Stdio, spawn};
use rt::testing::temp_dir;

const GIB: i64 = 1024 * 1024 * 1024;

/// A probe's output for an own Linux machine (what `ANDROID_PROBE_SCRIPT` prints), with `lines` added or replacing.
fn probe(lines: &[&str]) -> AndroidBoxProbe {
    let mut base = IndexMap::from([
        ("os", "Linux"),
        ("user", "jasper"),
        ("node", "/usr/bin/node"),
        ("node_version", "v22.11.0"),
        ("kvm", "direct"),
        ("ffmpeg", "libx264"),
        ("cpus", "24"),
        ("groups", "jasper sudo kvm"),
        ("kvm_mode", "660"),
        ("linger", "1"),
    ]);
    let mut render = Vec::new();
    for line in lines {
        let (key, value) = line.split_once('=').unwrap();
        if key == "render" {
            render.push((*line).to_owned());
        } else {
            base.insert(key, value);
        }
    }
    let lines: Vec<String> = base.iter().map(|(key, value)| format!("{key}={value}")).chain(render).collect();
    parse_android_probe(&lines.join("\n"))
}

/// The GPU lines of a probe on an RTX 3080 Ti desktop (driver 595.99.02, KDE on X11 at :0 letting the account in through
/// `xhost +SI:localuser`).
const NVIDIA_DESKTOP: [&str; 4] = ["nvidia=595.99.02", "nvidia_dev=1", "render=renderD128:nvidia:1", "x_display=:0"];

fn env(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}

/// GPU modes of an own machine's golden snapshot: tries -gpu host first only where the probe found a GPU it can render on and an X
/// display, then the software modes
#[test]
fn host_first_only_with_a_usable_gpu_and_display() {
    let revision = Some("37.3.10");
    let nvidia = usable_host_gpu(&probe(&NVIDIA_DESKTOP).gpu).unwrap();
    assert_eq!(nvidia.kind, HostGpuKind::Nvidia);
    assert_eq!(nvidia.env, env(&[("DISPLAY", ":0")]));
    assert_eq!(box_gpu_modes(DeviceHostKind::Byo, Some(&nvidia), None, revision), ["host", "swangle_indirect", "swiftshader_indirect"]);
    let mesa = usable_host_gpu(&probe(&["render=renderD128:amdgpu:1", "x_display=:1", "x_auth=/run/user/1000/gdm/Xauthority"]).gpu).unwrap();
    assert_eq!(mesa.kind, HostGpuKind::Mesa);
    assert_eq!(mesa.env, env(&[("DISPLAY", ":1"), ("XAUTHORITY", "/run/user/1000/gdm/Xauthority")]));
    // The emulator's host renderer is GLX: without a display it never boots (a headless server, a logged-out desktop).
    assert_eq!(usable_host_gpu(&probe(&NVIDIA_DESKTOP[..3]).gpu), None);
    // A driver loaded whose device nodes the account cannot open, or a virtual GPU: no host mode.
    let closed = ["nvidia=550.54.14", "nvidia_dev=0", "render=renderD128:virtio_gpu:1", "render=renderD129:amdgpu:0", "x_display=:0"];
    let closed = usable_host_gpu(&probe(&closed).gpu);
    assert_eq!(closed, None);
    assert_eq!(box_gpu_modes(DeviceHostKind::Byo, closed.as_ref(), None, revision), ["swangle_indirect", "swiftshader_indirect"]);
}

/// GPU modes of an own machine's golden snapshot: rented runners keep the device cache's order whatever their GPU
#[test]
fn rented_runners_keep_the_cache_order() {
    let gpu = usable_host_gpu(&probe(&NVIDIA_DESKTOP).gpu);
    assert!(gpu.is_some());
    assert!(!box_gpu_modes(DeviceHostKind::Box, gpu.as_ref(), None, Some("37.2.12")).contains(&"host"));
}

/// GPU modes of an own machine's golden snapshot: after host mode failed on a GPU and emulator, goes straight to software until
/// either changes
#[test]
fn a_failed_host_mode_is_remembered_until_gpu_or_emulator_change() {
    let gpu = usable_host_gpu(&probe(&NVIDIA_DESKTOP).gpu).unwrap();
    let failed_on = gpu_signature(&gpu, Some("37.2.12"));
    let modes = |gpu: &HostGpu, revision: &str| box_gpu_modes(DeviceHostKind::Byo, Some(gpu), Some(&failed_on), Some(revision));
    assert_eq!(modes(&gpu, "37.2.12"), ["swangle_indirect", "swiftshader_indirect"]);
    assert_eq!(modes(&gpu, "37.3.1")[0], "host");
    let lines: Vec<&str> = NVIDIA_DESKTOP.into_iter().chain(["nvidia=600.10.01"]).collect();
    let new_driver = usable_host_gpu(&probe(&lines).gpu).unwrap();
    assert_eq!(modes(&new_driver, "37.2.12")[0], "host");
}

/// GPU modes of an own machine's golden snapshot: a host boot counts only with a GPU renderer named and a frame that is not blank
#[test]
fn a_host_boot_needs_a_gpu_renderer_and_a_frame() {
    // `dumpsys SurfaceFlinger` and frame sizes of emulator 37.3.10 booted on that desktop.
    let nvidia = " ------------RE GLES------------\nGLES: Google (NVIDIA Corporation), Android Emulator OpenGL ES Translator (NVIDIA GeForce RTX 3080 Ti/PCIe/SSE2), OpenGL ES 3.1 (4.5.0 NVIDIA 595.99.02)\n";
    let swangle = " ------------RE GLES------------\nGLES: Google (Google Inc. (Google)), Android Emulator OpenGL ES Translator (ANGLE (Google, Vulkan 1.2.0 (SwiftShader Device (Subzero) (0x0000C0DE)), SwiftShader driver-5.0.0)), OpenGL ES 3.1 (OpenGL ES 3.1.0 (ANGLE 2.1.17841 git hash: 5fa2e61da947))\n";
    let home_screen = "779404\n";
    let problem = |dump: &str, frame: &str| host_render_problem(dump, frame).unwrap_or_default();
    assert_eq!(host_render_problem(nvidia, home_screen), None);
    let software = problem(swangle, home_screen);
    assert!(rt::re!(r"fell back to software rendering \(GLES: .*SwiftShader").test(&software), "{software}");
    assert!(problem(nvidia, "7980\n").contains("blank screen (a 7980-byte frame)"));
    // Nothing to confirm it by (a failed dump or capture, another dump format): it does not count.
    assert!(problem("Display 0 HWC layers:\n", home_screen).contains("could not be confirmed"));
    assert!(problem(nvidia, "").contains("could not be confirmed"));
}

/// an own Linux machine's probe problems: names /dev/kvm reached only through the desktop login, with the kvm group fix
#[test]
fn names_kvm_reached_only_through_the_desktop_login() {
    let problems = |lines: &[&str]| android_probe_problems(&probe(lines), "jasper");
    let found = problems(&["groups=jasper sudo"]);
    assert_eq!(found[0].code, MachineProblemCode::KvmPermission);
    let fix = found[0].fix.as_deref().unwrap();
    assert!(fix.contains("sudo usermod -aG kvm jasper") && fix.contains("log out and back in"), "{fix}");
    assert_eq!(problems(&[]), []);
    // A udev rule that opens /dev/kvm to everyone needs no group.
    assert_eq!(problems(&["groups=jasper", "kvm_mode=666"]), []);
    assert_eq!(problems(&["kvm=denied"])[0].code, MachineProblemCode::KvmPermission);
}

/// an own Linux machine's probe problems: names linger off with its fix
#[test]
fn names_linger_off() {
    let found = android_probe_problems(&probe(&["linger=0"]), "jasper");
    assert_eq!(found[0].code, MachineProblemCode::LingerOff);
    assert_eq!(found[0].fix.as_deref(), Some("sudo loginctl enable-linger jasper"));
}

/// an own Linux machine's probe problems: names none for an orq-agent running as root: it needs no kvm group and no linger
#[test]
fn names_none_for_root() {
    assert_eq!(android_probe_problems(&probe(&["user=root", "groups=root", "linger=0"]), "jasper"), []);
}

/// the ffmpeg install: ends root's apt-get when it is stopped
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn the_ffmpeg_install_ends_roots_apt_get_when_it_is_stopped() {
    let bin = temp_dir("orq-ffmpeg-stubs-");
    fs::symlink("/usr/bin/env", &bin.join("env")).await.unwrap();
    for (name, body) in [("sudo", r#"shift; exec "$@""#), ("apt-get", "echo started; (/bin/sleep 3; echo survived)")] {
        fs::write_file(&bin.join(name), format!("#!/bin/sh\n{body}\n")).await.unwrap();
        fs::chmod(&bin.join(name), 0o755).await.unwrap();
    }
    let env = [("PATH".to_owned(), bin.path().to_owned())].into_iter().collect();
    let stdio = [Stdio::Ignore, Stdio::Pipe, Stdio::Ignore].into();
    let child =
        spawn("/bin/sh", &["-c", &FFMPEG_INSTALL_SCRIPT], SpawnOptions { env: Some(env), detached: true, stdio, ..Default::default() }).unwrap();
    let closed = child.close_event();
    let output = rt::readline::create_interface(&child.stdout());
    let mut lines = output.lines();
    assert_eq!(lines.next().await.unwrap().unwrap(), "started");
    child.kill(SIGTERM);
    // stdout closes only once nothing the script started holds it.
    closed.await.unwrap();
    assert!(lines.next().await.is_none());
}

/// a Linux host's capacity: is the least of CPUs, memory, free disk and the hard cap
#[test]
fn capacity_is_the_least_of_cpus_memory_disk_and_cap() {
    let capacity = |cpus: i64, mem: i64, disk: Option<i64>| {
        box_android_capacity(&BoxAndroidCapacityInput { cpus, mem_available_bytes: Some(mem), running: 0, free_disk_bytes: disk })
    };
    assert_eq!(capacity(24, 90 * GIB, None), 12);
    assert_eq!(capacity(24, 90 * GIB, Some(10 * GIB)), 3);
    assert_eq!(capacity(8, 23 * GIB / 2, None), 2);
    assert_eq!(capacity(64, 512 * GIB, None), 16);
}
