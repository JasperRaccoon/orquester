//! Port of apps/daemon/src/devices/android/golden.test.ts.
use super::super::emulator::emulator_test::{Machine, proc_of};
use super::*;
use orq_api_5::api_pkg::device_profile;
use rt::abort::AbortController;
use std::cell::RefCell;

fn options(max_ms: i64, on_sample: Option<Rc<dyn Fn(f64)>>) -> SettleOptions {
    SettleOptions { max_ms, threshold: 60.0, on_sample }
}

/// settle: two quiet windows in a row, after the first-boot burst
#[rt::test(paused)]
async fn settle_needs_two_quiet_windows_in_a_row() {
    rt::time::mock_now(0);
    let mut samples = [350.0, 280.0, 40.0, 120.0, 30.0, 20.0, 10.0].into_iter();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let on_sample = seen.clone();
    let sample = || {
        let percent = samples.next().unwrap_or(5.0);
        async move {
            rt::time::advance(10_000).await;
            Ok(Some(percent))
        }
    };
    assert!(wait_for_settle(sample, options(300_000, Some(Rc::new(move |percent| on_sample.borrow_mut().push(percent))))).await.unwrap());
    assert_eq!(*seen.borrow(), [350.0, 280.0, 40.0, 120.0, 30.0, 20.0]);
}

/// settle: gives up after the limit (the snapshot is taken anyway); an exit fails it
#[rt::test(paused)]
async fn settle_gives_up_after_the_limit_and_fails_on_an_exit() {
    rt::time::mock_now(0);
    let busy = || async {
        rt::time::advance(10_000).await;
        Ok(Some(300.0))
    };
    assert!(!wait_for_settle(busy, options(60_000, None)).await.unwrap());
    assert!(wait_for_settle(|| async { Ok(None) }, options(60_000, None)).await.unwrap_err().message().contains("exited"));
}

/// golden and lease guest commands disable animations; loaded dialogs are dismissed
#[test]
fn guest_commands_disable_animations() {
    let animations = ["window_animation_scale 0", "transition_animation_scale 0", "animator_duration_scale 0"];
    for part in animations.into_iter().chain(["screen_off_timeout 2147483647", "hide_error_dialogs 1", "svc power stayon true"]) {
        assert!(GUEST_SETTINGS_SCRIPT.contains(part), "{part}");
    }
    for part in animations.into_iter().chain(["am broadcast -a android.intent.action.CLOSE_SYSTEM_DIALOGS"]) {
        assert!(LEASE_BOOT_SCRIPT.contains(part), "{part}");
    }
}

/// The guest of the cutout test.
struct Guest {
    calls: RefCell<Vec<String>>,
    spec: RefCell<String>,
    system_ui_pid: Cell<i64>,
}
impl Guest {
    fn answer(&self, command: String) -> String {
        self.calls.borrow_mut().push(command.clone());
        match command.as_str() {
            "shell dumpsys display" => return format!("mCutout cutoutSpec={{{}}} x", self.spec.borrow()),
            "shell cmd overlay list" => return "android\n[x] com.android.internal.emulation.pixel_9\n[ ] com.android.internal.emulation.pixel_8\n".into(),
            // What Pixel 9's emulation overlay answers (the rect is in pixels of the real panel too).
            "shell cmd overlay lookup android android:string/config_mainBuiltInDisplayCutoutRectApproximation" => return "m 484.5,0 h 110 v 141.5 h -110 z @left\n".into(),
            "shell cmd overlay lookup android android:bool/config_fillMainBuiltInDisplayCutout" => return "true\n".into(),
            "shell pidof com.android.systemui" => return format!("{}\n", self.system_ui_pid.get()),
            "shell kill 996" => self.system_ui_pid.set(1204),
            _ => {}
        }
        if command.starts_with("shell cmd overlay enable com.android.shell:OrqCutout") {
            self.spec.replace("m 221 33 @left @dp".into());
        }
        String::new()
    }
}

/// cutout: the pixel spec of the device emulation overlay is replaced by a dp one, as root, then adbd unroots
#[rt::test(paused)]
async fn cutout_is_replaced_by_a_dp_one_as_root() {
    let guest = Rc::new(Guest {
        calls: RefCell::default(),
        spec: RefCell::new("m 581.5,86.5 a 42,42 0 0 0 -84,0 42,42 0 0 0 84,0 z @left".into()),
        system_ui_pid: Cell::new(996),
    });
    let exec: ExecFn = Rc::new({
        let guest = guest.clone();
        move |_, args, _| {
            let stdout = guest.answer(args[2..].join(" "));
            Box::pin(async { Ok(ExecResult { stdout, ..Default::default() }) })
        }
    });
    let input =
        FixDisplayCutoutInput { exec, adb: "adb".into(), env: Env::new(), serial: "emulator-5554".into(), cutout_density: 420.0, signal: AbortController::new().signal() };
    assert_eq!(fix_display_cutout(input.clone()).await.unwrap(), CutoutFix::Fixed);
    let calls = guest.calls.take();
    let at = |command: &str| calls.iter().position(|call| call == command).unwrap_or_else(|| panic!("not run: {command}"));
    assert_eq!(calls[2..4], ["root", "wait-for-device"]);
    at("shell cmd overlay fabricate --target android --name OrqCutout android:string/config_mainBuiltInDisplayCutout 0x03 'm 221.524 32.952 a 16 16 0 0 0 -32 0 16 16 0 0 0 32 0 z @left @dp'");
    // The rect SystemUI sizes the hole's window by, and the fill: without them the hole is cut in half, or not drawn.
    at("shell cmd overlay fabricate --target android --name OrqCutoutRect android:string/config_mainBuiltInDisplayCutoutRectApproximation 0x03 'm 184.571 0 h 41.905 v 53.905 h -41.905 z @left @dp'");
    at("shell cmd overlay fabricate --target android --name OrqCutoutFill android:bool/config_fillMainBuiltInDisplayCutout 0x12 0xffffffff");
    let disabled = at("shell cmd overlay disable com.android.internal.emulation.pixel_9");
    let enabled = |name: &str| at(&format!("shell cmd overlay enable com.android.shell:{name}"));
    for name in ["OrqCutout", "OrqCutoutRect", "OrqCutoutFill"] {
        assert!(enabled(name) > disabled);
    }
    // SystemUI draws the new hole only once it starts again: killed (as root) after the overlays changed.
    assert!(at("shell kill 996") > enabled("OrqCutoutFill"));
    assert!(at("shell kill 996") < at("unroot"));
    assert_eq!(guest.system_ui_pid.get(), 1204);
    assert!(!calls.iter().any(|call| call.contains("pixel_8")));
    assert!(at("unroot") > enabled("OrqCutout"));
    // Already in dp (or none): nothing to do.
    assert_eq!(fix_display_cutout(input).await.unwrap(), CutoutFix::Kept);
    assert_eq!(*guest.calls.borrow(), ["shell dumpsys display"]);
}

struct FailedBoot {
    machine: Rc<Machine>,
    error: String,
    untracked: Vec<(String, bool)>,
    released: bool,
}

/// A golden boot on a Windows box whose renderer fails, which only the stderr log (`<log>.err`) tells. `stops`: whether the emulator can be
/// stopped, or cannot even be looked at after `emu kill`.
async fn failed_golden_boot(stops: bool) -> FailedBoot {
    let marker = ProcessMarker { key: "ANDROID_AVD_HOME".into(), value: "C:/root/avd".into() };
    let machine = Rc::new(Machine {
        on_spawn: Some(Box::new(|machine, options| {
            // Start-Process: stdout and stderr in two files; the renderer's errors are on stderr.
            let mut files = machine.files.borrow_mut();
            files.insert(format!("{}.err", options.log_path), "ERROR        | Could not start renderer\n".into());
            files.insert(options.log_path, "INFO         | Android emulator version 37.3.10.0 (build_id 14472402)\n".into());
            let mut qemu = proc_of(7202, "qemu-system-x86_64", 7202, 1, &[("ANDROID_AVD_HOME", "C:/root/avd")]);
            qemu.stat.ppid = 7200;
            machine.procs.borrow_mut().push(qemu);
            7200
        })),
        ..Default::default()
    });
    let exec: ExecFn = Rc::new({
        let machine = machine.clone();
        move |_, args, _| {
            if args.iter().any(|arg| arg == "kill") {
                if stops {
                    machine.procs.borrow_mut().clear();
                } else {
                    machine.unreachable.set(true);
                }
            }
            Box::pin(async { Ok(ExecResult::default()) })
        }
    });
    let released = Rc::new(Cell::new(false));
    let untracked: Rc<RefCell<Vec<(String, bool)>>> = Rc::default();
    let deps = GoldenDeps {
        exec,
        sdk: "C:/root/android-sdk".into(),
        avd_home: marker.value.clone(),
        logs: "C:/root/logs".into(),
        env: Env::new(),
        kvm: KvmMode::Direct,
        reserve_ports: Rc::new({
            let released = released.clone();
            move || {
                let released = released.clone();
                Box::pin(async move { Ok(ReservedPorts::new(EmulatorPorts { console_port: 5586, grpc_port: 8570 }, move || released.set(true))) })
            }
        }),
        track: Rc::new(|_| Box::pin(async { Ok(()) })),
        untrack: Rc::new({
            let untracked = untracked.clone();
            move |serial, stopped| {
                untracked.borrow_mut().push((serial.to_string(), stopped));
                Box::pin(async { Ok(()) })
            }
        }),
        helper_apks: vec![],
        logger: rt::console::silent(),
        marker,
        executor: Some(machine.clone()),
        gpu: Some("host".into()),
        snapshot_name: None,
        boot_timeout_ms: Some(0),
        cutout_density: None,
        density: None,
        check_render: None,
    };
    let made = create_golden_snapshot(device_profile("pixel-9").unwrap(), &deps, &AbortController::new().signal(), Rc::new(|_| {})).await;
    FailedBoot { error: made.unwrap_err().message().to_owned(), untracked: untracked.take(), released: released.get(), machine }
}

/// golden: a renderer failure written only to the stderr log (a Windows box's `<log>.err`) fails the boot at once
#[rt::test]
async fn a_renderer_failure_in_the_stderr_log_fails_the_boot() {
    let boot = failed_golden_boot(true).await;
    assert_eq!(boot.error, "the emulator could not start its renderer");
    assert!(boot.machine.procs.borrow().is_empty(), "the stuck emulator was stopped");
    assert_eq!(boot.untracked, [("emulator-5586".to_owned(), true)]);
    assert!(boot.released);
}

/// golden: an emulator that could not be stopped after a failed boot is untracked as not stopped
#[rt::test]
async fn an_emulator_that_could_not_be_stopped_is_untracked_as_not_stopped() {
    let boot = failed_golden_boot(false).await;
    assert_eq!(boot.error, "the emulator could not start its renderer");
    assert_eq!(boot.untracked, [("emulator-5586".to_owned(), false)]);
}
