//! Port of apps/daemon/src/devices/hosts/box/win32-remote.test.ts.
use super::*;
use orq_devices_1::devices::android::env::android_layout_at;
use rt::abort::AbortController;
use std::cell::RefCell;

fn fixture(name: &str) -> String {
    rt::testing::fixture(&format!("devices/fixtures/win32/{name}"))
}
fn gb(n: f64) -> i64 {
    (n * GB) as i64
}
/// The mini PC as its probe printed it.
fn mini_pc() -> WindowsAndroidProbe {
    parse_windows_probe(&fixture("probe-minipc.txt")).unwrap()
}
fn problems(probe: &WindowsAndroidProbe, desktop_session: bool, golden_gpu: Option<&str>) -> Vec<MachineProblem> {
    windows_probe_problems(probe, &WindowsProblemsInput { machine: "minipc".into(), desktop_session, golden_gpu: golden_gpu.map(str::to_owned) })
}

// Windows probe

/// reads the mini PC's probe: the device root in the user's profile, WHPX on, the Radeon as the GPU
#[test]
fn reads_the_mini_pcs_probe() {
    let probe = mini_pc();
    assert_eq!(probe.root.as_deref(), Some("C:/Users/user/.orquester/devices"));
    assert_eq!(probe.console_user.as_deref(), Some(r"DESKTOP-EXAMPLE\user"));
    assert_eq!(probe.cpus, 16);
    assert_eq!(probe.accel, None);
    assert!(whpx_ready(&probe));
    // The USB monitor's virtual adapter is no GPU to render on.
    assert_eq!(windows_host_gpu(&probe.gpus).map(|gpu| gpu.name.as_str()), Some("AMD Radeon(TM) Graphics"));
    assert_eq!(problems(&probe, true, None), []);
}

/// takes the JSON line among PowerShell's other output
#[test]
fn takes_the_json_line_among_other_output() {
    let probe = parse_windows_probe(&format!("#< CLIXML\r\n{}<Objs Version=\"1.1.0.1\"></Objs>\r\n", fixture("probe-minipc.txt"))).unwrap();
    assert_eq!(probe.cpus, 16);
    assert!(parse_windows_probe("#< CLIXML\r\n<Objs/>").unwrap_err().message().contains("no result"));
}

/// reads emulator -accel-check: usable, or the reason it is not
#[test]
fn reads_accel_check() {
    let kvm = AccelCheck { status: Some(0), message: "KVM (version 12) is installed and usable.".into() };
    assert_eq!(parse_accel_check(&fixture("accel-check-kvm.txt")), kvm);
    let off = parse_accel_check("accel:\r\n4\r\nWHPX is not installed or not enabled.\r\naccel\r\n");
    assert_eq!(off.status, Some(4));
    assert!(!whpx_ready(&WindowsAndroidProbe { accel: Some(off), ..mini_pc() }));
}

/// names WHPX being off with the exact fix, and a hypervisor not running yet with a restart
#[test]
fn names_whpx_being_off_with_its_fix() {
    let disabled = problems(&WindowsAndroidProbe { hypervisor_platform: Some(2), hypervisor_present: false, ..mini_pc() }, true, None);
    assert_eq!(disabled[0].code, MachineProblemCode::WhpxOff);
    assert!(disabled[0].fix.as_ref().unwrap().contains("Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All, then restart minipc"));
    let pending = problems(&WindowsAndroidProbe { hypervisor_present: false, ..mini_pc() }, true, None);
    assert!(pending[0].fix.as_ref().unwrap().starts_with("Restart minipc"));
}

/// names a missing desktop session with its fix, unless the GPU already renders from the service session
#[test]
fn names_a_missing_desktop_session_with_its_fix() {
    let signed_in = problems(&mini_pc(), false, None);
    assert_eq!(signed_in[0].code, MachineProblemCode::NoDesktopSession);
    assert!(signed_in[0].fix.as_ref().unwrap().contains("Sign out of minipc and back in"));
    let nobody = problems(&WindowsAndroidProbe { console_user: None, ..mini_pc() }, false, None);
    assert!(nobody[0].fix.as_ref().unwrap().contains("automatic sign-in for user on minipc: run Sysinternals Autologon"));
    // The helper is installed, but no session runs it.
    assert_eq!(problems(&WindowsAndroidProbe { console_user: None, ..mini_pc() }, true, None), nobody);
    assert_eq!(problems(&mini_pc(), false, Some("angle_indirect")), []);
    // A `-gpu host` snapshot is no use without the session: its leases boot cold in another mode.
    assert_eq!(problems(&mini_pc(), false, Some("host"))[0].code, MachineProblemCode::NoDesktopSession);
}

// Windows capacity

/// fits exactly one emulator on the mini PC (6.9 GB usable, 4.6 GB free at idle), and keeps it while it runs
#[test]
fn fits_one_emulator_on_the_mini_pc() {
    let capacity = |free_mem_bytes, running| windows_android_capacity(&WindowsAndroidCapacityInput { cpus: 16, free_mem_bytes, running, free_disk_bytes: Some(gb(213.0)) });
    assert_eq!(capacity(Some(gb(4.6)), 0), 1);
    let free = mini_pc().free_mem_bytes;
    assert!(free.is_some());
    assert_eq!(capacity(free, 0), 1);
    // Its own emulator's memory is out of the free figure: still one, never two.
    assert_eq!(capacity(Some(gb(2.4)), 1), 1);
    assert_eq!(capacity(Some(gb(1.2)), 0), 0);
}

/// grows with free memory, bounded by CPUs and disk
#[test]
fn capacity_grows_with_free_memory() {
    let capacity = |cpus, disk| windows_android_capacity(&WindowsAndroidCapacityInput { cpus, free_mem_bytes: Some(gb(20.0)), running: 0, free_disk_bytes: Some(gb(disk)) });
    assert_eq!(capacity(16, 500.0), 8);
    assert_eq!(capacity(4, 500.0), 2);
    assert_eq!(capacity(16, 7.0), 1);
}

// Windows GPU modes

fn radeon() -> WindowsGpuAdapter {
    WindowsGpuAdapter { name: "AMD Radeon(TM) Graphics".into(), driver: "31.0.12027.9001".into(), status: "OK".into() }
}
fn plan(desktop_session: bool, gpu: Option<WindowsGpuAdapter>, failed: &WindowsGpuFailures, revision: &str) -> Vec<WindowsGpuAttempt> {
    windows_gpu_plan(&WindowsGpuPlanInput { desktop_session, gpu, failed: failed.clone(), emulator_revision: Some(revision.into()) })
}
fn modes(plan: &[WindowsGpuAttempt]) -> Vec<String> {
    plan.iter().map(|attempt| format!("{}@{}", attempt.gpu, attempt.session)).collect()
}

/// tries -gpu host in the desktop session only with the helper, then ANGLE from the service session, then software
#[test]
fn tries_host_then_angle_then_software() {
    let none = WindowsGpuFailures::new();
    assert_eq!(modes(&plan(true, Some(radeon()), &none, "37.3.10")), ["host@desktop", "angle_indirect@service", "swiftshader_indirect@service"]);
    assert_eq!(modes(&plan(false, Some(radeon()), &none, "37.3.10")), ["angle_indirect@service", "swiftshader_indirect@service"]);
    assert_eq!(modes(&plan(true, None, &none, "37.3.10")), ["swiftshader_indirect@service"]);
}

/// skips a remembered failure until the driver or the emulator changes
#[test]
fn skips_a_remembered_failure() {
    let failed = WindowsGpuFailures::from_iter([(WINDOWS_HOST_GPU_MODE, windows_gpu_signature(&radeon(), Some("37.3.10")))]);
    assert_eq!(modes(&plan(true, Some(radeon()), &failed, "37.3.10")), ["angle_indirect@service", "swiftshader_indirect@service"]);
    assert_eq!(modes(&plan(true, Some(WindowsGpuAdapter { driver: "32.0.1".into(), ..radeon() }), &failed, "37.3.10"))[0], "host@desktop");
    assert_eq!(modes(&plan(true, Some(radeon()), &failed, "37.4.1"))[0], "host@desktop");
}

/// falls back in order, remembering a hardware mode that rendered in software but not a missing desktop session
#[rt::test]
async fn falls_back_in_order() {
    let plan = plan(true, Some(radeon()), &WindowsGpuFailures::new(), "37.3.10");
    let remembered = RefCell::new(Vec::new());
    let signal = AbortController::new().signal();
    let worked = try_gpu_modes(
        &plan,
        async |attempt| match attempt.gpu {
            WindowsGpuMode::Host => Err(NoDesktopSessionError::default().into()),
            WindowsGpuMode::AngleIndirect => Err(Error::new("-gpu angle_indirect rendered in software")),
            WindowsGpuMode::SwiftshaderIndirect => Ok(()),
        },
        async |attempt, failed| {
            remembered.borrow_mut().push(format!("{}:{failed}", attempt.gpu));
            Ok(())
        },
        &signal,
    );
    assert_eq!(worked.await.unwrap().gpu, WINDOWS_SOFTWARE_GPU_MODE);
    assert_eq!(*remembered.borrow(), ["angle_indirect:true"]);
}

/// remembers no GPU failure when no mode works: the machine has another problem
#[rt::test]
async fn remembers_no_failure_when_no_mode_works() {
    let plan = plan(true, Some(radeon()), &WindowsGpuFailures::new(), "37.3.10");
    let remembered = RefCell::new(Vec::new());
    let remember = async |attempt: WindowsGpuAttempt, failed: bool| {
        remembered.borrow_mut().push(format!("{}:{failed}", attempt.gpu));
        Ok(())
    };
    let tried = try_gpu_modes(&plan, async |_| Err(Error::new("KO: disk full")), remember, &AbortController::new().signal()).await;
    assert_eq!(tried.unwrap_err().message(), "host: KO: disk full; angle_indirect: KO: disk full; swiftshader_indirect: KO: disk full");
    assert_eq!(*remembered.borrow(), Vec::<String>::new());
}

/// boots a lease from a -gpu host snapshot only with a desktop session, else cold with the service session's best mode
#[test]
fn boots_a_lease_from_a_host_snapshot_only_with_a_desktop_session() {
    let none = WindowsGpuFailures::new();
    let golden = |gpu| Some(WindowsGoldenRef { gpu, snapshot: "orq-golden" });
    let warm = |gpu: &str| WindowsLeaseLaunch { gpu: gpu.into(), snapshot: Some("orq-golden".into()), cold_boot: false };
    let service = plan(false, Some(radeon()), &none, "37.3.10");
    assert_eq!(windows_lease_launch(golden("host"), &plan(true, Some(radeon()), &none, "37.3.10"), true), warm("host"));
    assert_eq!(windows_lease_launch(golden("host"), &service, false), WindowsLeaseLaunch { gpu: "angle_indirect".into(), snapshot: None, cold_boot: true });
    assert_eq!(windows_lease_launch(golden("angle_indirect"), &service, false), warm("angle_indirect"));
    assert_eq!(windows_launch_session(&["-avd", "orq-pixel-9", "-gpu", "host"]), WindowsSession::Desktop);
    assert_eq!(windows_launch_session(&["-avd", "orq-pixel-9", "-gpu", "angle_indirect"]), WindowsSession::Service);
}

/// tells hardware rendering from software in SurfaceFlinger's GLES line, else in the emulator's log
#[test]
fn tells_hardware_rendering_from_software() {
    let hardware = "GLES: Google (Google Inc.), Android Emulator OpenGL ES Translator (ANGLE (AMD, AMD Radeon(TM) Graphics Direct3D11 vs_5_0 ps_5_0, D3D11)), OpenGL ES 3.0";
    assert_eq!(windows_renders_in_software(&format!("Display 0\n{hardware}\n"), ""), Some(false));
    let basic = "GLES: Google (Google Inc.), Android Emulator OpenGL ES Translator (ANGLE (Microsoft, Microsoft Basic Render Driver Direct3D11 vs_5_0 ps_5_0, D3D11)), OpenGL ES 3.0";
    assert_eq!(windows_renders_in_software(basic, ""), Some(true));
    assert_eq!(windows_renders_in_software("", "INFO | Graphics Adapter Android Emulator OpenGL ES Translator (Google SwiftShader)"), Some(true));
    assert_eq!(windows_renders_in_software("", ""), None);
}

// Windows command lines and scripts

/// quotes arguments the way CommandLineToArgvW splits them back
#[test]
fn quotes_arguments() {
    assert_eq!(windows_command_line(&["-avd", "orq-pixel-9", "-gpu", "host"]), "-avd orq-pixel-9 -gpu host");
    assert_eq!(
        windows_command_line(&[r"C:\Program Files\x", "", r#"say "hi""#, r"C:\dir with space\"]),
        r#""C:\Program Files\x" "" "say \"hi\"" "C:\dir with space\\""#
    );
}

/// runs constant scripts through -EncodedCommand with the execution policy bypassed
#[test]
fn runs_constant_scripts_through_encoded_command() {
    let PowerShellCommand { command, args } = powershell_command(WIN_PROBE_SCRIPT);
    assert_eq!(command, "powershell.exe");
    let (encoded, flags) = args.split_last().unwrap();
    assert_eq!(flags, ["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand"]);
    assert_eq!(rt::buffer::to_utf16le(&rt::base64::decode(encoded)), format!("{POWERSHELL_PRELUDE}{WIN_PROBE_SCRIPT}"));
    // Within CreateProcess's command line limit.
    assert!(args.join(" ").len() < 32_000);
}

/// gives the tools a Windows PATH and paths, no XDG variables
#[test]
fn gives_the_tools_a_windows_path() {
    let root = "C:/Users/user/.orquester/devices";
    let env = build_windows_android_env(&android_layout_at(root), &mini_pc(), &WindowsAndroidEnvOptions { root: root.into(), adb_port: 17_000 });
    let expected = rt::re!(r"^C:\\Users\\user\\\.orquester\\devices\\node;C:\\Users\\user\\\.orquester\\devices\\android-sdk\\platform-tools;.*;C:\\WINDOWS\\system32;");
    assert!(expected.test(&env["PATH"]), "{}", env["PATH"]);
    assert_eq!(env["JAVA_HOME"], format!("{root}/jre"));
    assert_eq!(env["ANDROID_ADB_SERVER_PORT"], "17000");
    assert_eq!(env["USER"], "user");
    assert!(!env.keys().any(|key| key.starts_with("XDG_")));
}

/// gives the AVD 1536 MB of guest RAM
#[test]
fn gives_the_avd_its_guest_ram() {
    let patched = patch_windows_avd_config("hw.cpu.ncore=2\nhw.ramSize=2048\n");
    assert_eq!(patched, "hw.cpu.ncore=2\nhw.ramSize=1536\n");
    assert!(has_windows_avd_ram(&patched));
    assert!(!has_windows_avd_ram("hw.ramSize=2048\n"));
}
