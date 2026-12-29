//! Port of apps/daemon/src/devices/hosts/box/win32-android-host.ts: an owner's Windows machine running Android emulators,
//! a paired `windows` machine (its orq-agent reports `win32`) with Device simulators on. The shared Android modules
//! (`devices/android/*`, `create_avd`) run there through the Windows executor (`win32_executor.rs`); what is Windows-specific is in
//! `win32_remote.rs`.
//!
//! Preparing ([`BoxWindowsAndroidHost::prepare`]; idempotent, reuses what runs):
//! 1. the PowerShell probe: the device root in the signed-in user's profile, WHPX (the feature on and the hypervisor running, else the
//!    host needs the owner, with the exact fix), memory, CPUs, disk, GPUs; reattach to what `android-host.json`
//!    records;
//! 2. the pinned archives (Node, the Temurin JRE, platform-tools, the emulator with its `package.xml`, cmdline-tools, the x86_64
//!    `google_apis` image), each checked by SHA-256 there; then `emulator -accel-check` must report WHPX usable;
//! 3. the pinned npm tools (the shipped lockfile, `npm ci --ignore-scripts` with the pinned Node), the scrcpy-server jar;
//! 4. the profiles' AVDs (1536 MB guest RAM) and the first profile's golden snapshot `orq-golden`, trying `-gpu host` in the desktop
//!    session (only with orq-agent's desktop-session helper), `-gpu angle_indirect` from the service session, then
//!    `swiftshader_indirect`; a hardware mode that fails while a later one works is remembered in
//!    `android-host.json` (`windowsGpuFailed`) for that GPU, driver and emulator;
//! 5. adb's server, the hub (`hub-launcher.mjs` uploaded, `--require-token`, its token read from its state file there) and the
//!    agent-device daemon, both forwarded here; agent-device on this machine.
//!
//! Leases boot read-only from `orq-golden` with its GPU mode; cold, with the best service-session mode, when that mode needs a desktop
//! session the box has none of now. Video goes through the daemon's hub proxy (the direct stream gate does not run on Windows yet).
use super::android_host_base::{
    BoxAndroidHostBase, BoxAndroidHostBaseDeps, BoxAndroidHostHooks, CheckRenderFn, LaunchProgress, Phase, creating_avd, failure_of, helper_checks, link_fn,
    mark_working, readiness_check, sdk_paths, stdout_of, tool_current,
};
use super::win32_executor::{PowerShellOptions, WindowsExecutorOptions, run_power_shell, windows_box_executor};
use super::win32_remote::{
    WINDOWS_ANDROID_ARTIFACTS, WINDOWS_EMULATOR_BYTES, WINDOWS_EMULATOR_PACKAGE_XML, WINDOWS_HOST_GPU_MODE, WINDOWS_SOFTWARE_GPU_MODE,
    WINDOWS_TOOLCHAIN_DISK_BYTES, WIN_CONSOLE_USER_SCRIPT, WIN_INSTALL_ARCHIVE_SCRIPT, WIN_PROBE_SCRIPT, NoDesktopSessionError, WindowsAndroidCapacityInput,
    WindowsAndroidEnvOptions, WindowsAndroidProbe, WindowsArtifact, WindowsArtifactId, WindowsGpuAdapter, WindowsGpuAttempt, WindowsGpuMode,
    WindowsGpuPlanInput, WindowsLeaseLaunch, WindowsProblemsInput, build_windows_android_env, has_windows_avd_ram, parse_windows_probe,
    patch_windows_avd_config, read_gpu_failures, try_gpu_modes, whpx_problem, whpx_ready, windows_android_capacity, windows_artifact_zip,
    windows_capacity_basis, windows_gpu_plan, windows_gpu_signature, windows_host_gpu, windows_lease_launch, windows_node_path, windows_npm_cli,
    windows_probe_problems, windows_renders_in_software,
};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    DEVICE_PLATFORM_LABELS, DeviceCapacity, DeviceHostKind, DeviceHostStatus, DeviceProfile, DeviceReadinessCheck, DeviceReadinessState,
    MachineProblem, box_device_host_id,
};
use orq_boxes_github_1::boxes::github::device_cache::DEVICE_TOOL_VERSIONS;
use orq_devices_1::devices::android::emulator::{EmulatorLaunch, read_emulator_log};
use orq_devices_1::devices::android::env::{adb_server_port, android_layout_at};
use orq_devices_1::devices::android::exec::{ExecOptions, last_line};
use orq_devices_1::devices::android::readiness::fix_actions;
use orq_devices_1::devices::android::state::EmulatorRecord;
use orq_devices_1::devices::errors::{DeviceErrorCodeOrGeneric as Code, is_device_error, refuse};
use orq_devices_1::devices::host::{DeviceHost, DeviceHostProgressState, DeviceHostState, ProgressFn};
use orq_devices_1::devices::toolchain::npm_tools::{NATIVE_PREBUILDS, NPM_CI_ARGS};
use orq_devices_2::devices::toolchain::android_sdk::{CreateAvdDeps, adb_path, avd_dir, clear_golden, create_avd};
use orq_devices_2::devices::toolchain::DeviceToolName;
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::{BoxAvdState, BoxGolden, box_avd_state, box_golden};
use orq_devices_hosts_1::devices::hosts::r#box::remote::write_box_tool_locks;
use orq_devices_hosts_2::devices::hosts::r#box::host::or_exit;
use orq_devices_hosts_2::devices::hosts::r#box::problems::{UnreachableOs, unreachable_problem};
use rt::abort::AbortSignal;
use rt::json::{self, Value};
use rt::path::posix;
use rt::{Env, Error, Promise, num, str16};
use std::cell::RefCell;
use std::rc::Rc;

const PROBE_MS: i64 = 3 * 60_000;
/// One archive: download (the system image is 1.7 GB), check, unpack.
const ARTIFACT_MS: i64 = 60 * 60_000;
const INSTALL_MS: i64 = 20 * 60_000;

/// The state file's key for the hardware GPU modes that failed (`WindowsGpuFailures`).
const GPU_FAILED_KEY: &str = "windowsGpuFailed";

/// What only this kind of host keeps.
#[derive(Default)]
pub struct BoxWindowsAndroidHostState {
    probe: RefCell<Option<WindowsAndroidProbe>>,
    /// What of the pinned toolchain is in place.
    installed: RefCell<IndexMap<WindowsArtifactId, bool>>,
    /// The GPU mode the first profile's golden snapshot was made with; `None`: none yet.
    golden_gpu: RefCell<Option<String>>,
}

/// An owner's Windows machine's Android emulators.
pub type BoxWindowsAndroidHost = BoxAndroidHostBase<BoxWindowsAndroidHostState>;
impl BoxWindowsAndroidHost {
    /// The host `box:<boxId>`; nothing runs there before [`Self::prepare`].
    pub fn new(deps: BoxAndroidHostBaseDeps) -> Rc<Self> {
        Self::create(box_device_host_id(&deps.box_id), deps, BoxWindowsAndroidHostState::default(), |link, host| {
            let host = host.clone();
            let root = Rc::new(move || Some(host.upgrade()?.layout.borrow().as_ref()?.devices.clone()));
            windows_box_executor(link, WindowsExecutorOptions { root })
        })
    }
}
#[async_trait(?Send)]
impl BoxAndroidHostHooks for BoxWindowsAndroidHost {
    const BOOT_MS: i64 = 6 * 60_000;
    const GOLDEN_BOOT_MS: i64 = 6 * 60_000;
    const START_SERVER_MS: i64 = 60_000;
    const SAMPLE_MS: i64 = 30_000;
    const PID_POLL_MS: i64 = 500;
    const KILL_SERVER_MS: i64 = 20_000;
    const PLACE: &'static str = "machine";
    const EMULATOR_BYTES: f64 = WINDOWS_EMULATOR_BYTES;

    fn host_kind(&self) -> DeviceHostKind {
        DeviceHostKind::Byo
    }
    fn host_state(&self) -> DeviceHostState {
        let state = |status, detail: &str| DeviceHostState { status, detail: Some(detail.to_owned()) };
        if !(self.deps.settings)().android.enabled {
            return state(DeviceHostStatus::Disabled, &format!("{} is off in Settings → Devices.", DEVICE_PLATFORM_LABELS.android));
        }
        let Some(record) = (self.deps.record)().filter(|record| !matches!(record.state.as_str(), "destroyed" | "destroying" | "destroy-failed")) else {
            return state(DeviceHostStatus::Stopping, "The machine is being removed.");
        };
        if record.state == "pairing" {
            return state(DeviceHostStatus::NeedsSetup, "Pair this machine first (Settings → Machines).");
        }
        if !self.connected() {
            return state(DeviceHostStatus::Unreachable, "Your Windows machine is offline (its orq-agent is not connected).");
        }
        self.phase_state()
    }
    async fn refresh_host(&self, signal: Option<&AbortSignal>) {
        if self.connected() && self.phase.get() != Phase::Preparing {
            if let Err(error) = self.probe_again(signal).await {
                self.warn(format!("probing {} failed {}", self.id, error.message()));
            }
            self.checked_at.replace(Some(rt::date::now_iso()));
            self.emit_change();
        }
    }
    fn host_capacity(&self) -> DeviceCapacity {
        let used = self.leased_count();
        let probe = self.own.probe.borrow().clone();
        let Some(probe) = probe.filter(|_| (self.deps.settings)().android.enabled) else {
            return DeviceCapacity { used, total: 0, basis: None };
        };
        let probed_at = self.sampled_at.borrow().clone().unwrap_or_else(rt::date::now_iso);
        DeviceCapacity { used, total: self.capacity_total(), basis: Some(windows_capacity_basis(&probe, self.mem_available.get(), &probed_at)) }
    }
    fn host_problems(&self) -> Vec<MachineProblem> {
        let machine = self.machine_name();
        if !self.connected() && (self.deps.record)().is_some_and(|record| record.state == "ready") {
            return vec![unreachable_problem(&machine, UnreachableOs::Linux)];
        }
        let input = WindowsProblemsInput { machine, desktop_session: self.desktop_session(), golden_gpu: self.own.golden_gpu.borrow().clone() };
        self.own.probe.borrow().as_ref().map(|probe| windows_probe_problems(probe, &input)).unwrap_or_default()
    }
    async fn destroy_host(&self) -> rt::Result<()> {
        refuse(Code::InvalidArgument, format!("{} is your own machine: it is never destroyed.", self.deps.label))
    }
    async fn prepare_steps(&self, signal: &AbortSignal) -> rt::Result<()> {
        use DeviceHostProgressState::{Done, Running, Skipped};
        self.work_on("whpx");
        self.step("whpx", "Checking the machine", Running, 2, None);
        let probe = self.probe_box(Some(signal)).await?;
        self.require_basics(&probe)?;
        let layout = self.layout()?;
        self.step("whpx", "Checking the machine", Done, 5, Some(&format!("WHPX on, {} CPUs, {} free", probe.cpus, gib(probe.free_mem_bytes))));
        for dir in [
            &layout.devices,
            &layout.tmp,
            &layout.home,
            &layout.android_user,
            &layout.logs,
            &layout.uploads,
            &layout.hub_state,
            &layout.downloads,
            &layout.npm_cache,
            &layout.agent_device_state,
            &layout.agent_device_home,
            &layout.agent_device_claims,
            &layout.runtime,
        ] {
            self.x.mkdir(dir, None).await?;
        }
        self.reattach().await?;

        self.refresh_installed().await?;
        let missing: Vec<&WindowsArtifact> = WINDOWS_ANDROID_ARTIFACTS.iter().filter(|artifact| !self.is_installed(artifact.id)).collect();
        if !missing.is_empty()
            && let Some(free) = probe.disk_free_bytes.filter(|free| *free < WINDOWS_TOOLCHAIN_DISK_BYTES)
        {
            self.work_on("disk");
            let message = format!(
                "{} needs about {} free on its system drive for the Android tools (it has {}): free some space there, then try again.",
                self.deps.label,
                gib(Some(WINDOWS_TOOLCHAIN_DISK_BYTES)),
                gib(Some(free))
            );
            return refuse(Code::PlatformNotReady, message);
        }
        for (index, artifact) in missing.iter().enumerate() {
            let percent = 6 + num::round(index as f64 / missing.len() as f64 * 40.0) as i64;
            self.install_artifact(artifact, signal, percent).await?;
        }
        if missing.iter().any(|artifact| artifact.id == WindowsArtifactId::Emulator) {
            // The emulator's own WHPX check, now that it is there.
            self.require_basics(&self.probe_box(Some(signal)).await?)?;
        }

        if self.tools_current() {
            self.step("tools", "Device tools", Skipped, 50, Some("Already installed"));
        } else {
            self.install_tools(signal).await?;
        }
        self.seed_scrcpy_server(signal).await?;

        self.ensure_avds(signal).await?;
        if let Some(first) = self.profiles().into_iter().next() {
            self.prepare_golden(first, signal).await?;
        }
        Ok(())
    }
    /// The profile's usable golden snapshot, made here when missing; `None` when it cannot be made now (instances of an older AVD run).
    fn ensure_golden(&self, profile: DeviceProfile, signal: &AbortSignal, on_progress: ProgressFn) -> Promise<rt::Result<Option<BoxGolden>>> {
        let (host, signal, id) = (self.rc(), signal.clone(), profile.id.clone());
        self.queue.run(&id, async move { host.ensure_golden_now(&profile, &signal, on_progress).await })
    }
    fn checks(&self) -> Vec<DeviceReadinessCheck> {
        let probe = self.own.probe.borrow().clone();
        let fix = Some(fix_actions::SDK);
        let whpx = |ok: bool, detail: &str| readiness_check("whpx", "Windows Hypervisor Platform (WHPX)", ok, detail, None);
        let mut checks = vec![match &probe {
            None => whpx(false, "Not checked yet"),
            Some(probe) => match whpx_problem(probe, &self.machine_name()) {
                Some(problem) => DeviceReadinessCheck { state: DeviceReadinessState::Error, ..whpx(false, &with_fix(&problem)) },
                None => {
                    let said = probe.accel.as_ref().map(|accel| accel.message.as_str()).filter(|message| !message.is_empty());
                    whpx(true, said.unwrap_or("On, and the hypervisor is running"))
                }
            },
        }];
        for artifact in WINDOWS_ANDROID_ARTIFACTS {
            let ok = self.is_installed(artifact.id);
            let detail = if ok { artifact.version } else { "Not installed" };
            checks.push(readiness_check(&format!("win:{}", artifact.id), artifact.label, ok, detail, fix));
        }
        for name in [DeviceToolName::ExpoDeviceHub, DeviceToolName::AgentDevice] {
            let ok = tool_current(self.tool_versions.borrow().as_ref(), name);
            let detail = if ok { &DEVICE_TOOL_VERSIONS[&name] } else { "Not installed" };
            checks.push(readiness_check(&format!("tool:{name}"), name.as_str(), ok, detail, fix));
        }
        checks.push(readiness_check("gpu", "Graphics", true, &self.graphics(), None));
        checks.extend(helper_checks(self.local_cli.borrow().is_some(), self.hub().as_deref(), self.agent().as_deref()));
        mark_working(checks, self.working.borrow().as_deref())
    }
    /// With nobody signed in at the last probe, look again: automatic sign-in may finish after orq-agent connects.
    async fn sampled(&self) {
        if self.own.probe.borrow().as_ref().is_none_or(|probe| probe.console_user.is_some()) {
            return;
        }
        let Ok(value) = run_power_shell(&link_fn(&self.deps), WIN_CONSOLE_USER_SCRIPT, PowerShellOptions::default()).await else { return };
        let Some(user) = value.get("consoleUser").and_then(Value::as_str).filter(|user| !user.is_empty()) else { return };
        if let Some(probe) = self.own.probe.borrow_mut().as_mut() {
            probe.console_user = Some(user.to_owned());
        }
        self.emit_change();
    }
    fn capacity_total(&self) -> i64 {
        let probe = self.own.probe.borrow();
        let Some(probe) = probe.as_ref().filter(|probe| whpx_ready(probe)) else { return 0 };
        windows_android_capacity(&WindowsAndroidCapacityInput {
            cpus: probe.cpus,
            free_mem_bytes: self.mem_available.get().or(probe.free_mem_bytes),
            running: self.emulators.borrow().values().filter(|record| !record.golden).count() as i64,
            free_disk_bytes: probe.disk_free_bytes,
        })
    }
    async fn launch_lease(
        &self,
        profile: &DeviceProfile,
        golden: Option<BoxGolden>,
        lease_id: &str,
        signal: &AbortSignal,
        progress: &LaunchProgress,
    ) -> rt::Result<EmulatorRecord> {
        let plan = self.gpu_plan().await?;
        let how = windows_lease_launch(golden.as_ref().map(Into::into), &plan, self.desktop_session());
        let mut started = self.launch(profile, lease_id, emulator_launch(how.clone()), signal, progress).await;
        if let Err(error) = &started
            && !signal.aborted()
            && (how.snapshot.is_some() || error.is::<NoDesktopSessionError>())
            && !is_device_error(error)
        {
            // The snapshot did not load (another emulator build, a broken restore): boot it cold. Nobody signed in at the desktop: in
            // a mode that does without it.
            let from = how.snapshot.as_deref().unwrap_or("a cold start");
            self.warn(format!("{} on {} did not boot from {from} ({}); booting it cold", profile.id, self.id, error.message()));
            progress("start-device", format!("Starting {} (cold boot)", profile.label));
            let cold = if error.is::<NoDesktopSessionError>() {
                windows_lease_launch(golden.as_ref().map(Into::into), &plan, false)
            } else {
                WindowsLeaseLaunch { gpu: how.gpu, snapshot: None, cold_boot: true }
            };
            started = self.launch(profile, lease_id, emulator_launch(cold), signal, progress).await;
        }
        started
    }
    fn node_path(&self) -> String {
        self.layout.borrow().as_ref().map(|layout| windows_node_path(&layout.devices)).unwrap_or_default()
    }
    fn launch_env(&self, _gpu: &str) -> Env {
        self.env()
    }
    /// Start-Process keeps stdout and stderr apart.
    fn log_files(&self, log_path: &str) -> Vec<String> {
        vec![log_path.to_owned(), format!("{log_path}.err")]
    }
    async fn emulator_log(&self, log_path: &str) -> rt::Result<String> {
        read_emulator_log(&*self.x, log_path).await
    }
    fn capacity_limit(&self, total: i64) -> String {
        format!("{total} emulator{} now (its free memory decides)", if total == 1 { "" } else { "s" })
    }
}

/// Whether an AVD can boot leases here ([`BoxWindowsAndroidHost::avd_usable`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum AvdUse {
    Usable,
    Outdated,
    Missing,
}

// Preparing
impl BoxWindowsAndroidHost {
    /// What the owner must fix before anything is installed: a user profile for the device root, and WHPX.
    fn require_basics(&self, probe: &WindowsAndroidProbe) -> rt::Result<()> {
        if probe.root.as_ref().is_none_or(|root| root.is_empty()) {
            let message = format!(
                "{} has no user profile to keep the Android tools in: sign in to it once with the account that will use it, then try again.",
                self.deps.label
            );
            return refuse(Code::PlatformNotReady, message);
        }
        match whpx_problem(probe, &self.machine_name()) {
            Some(whpx) => refuse(Code::PlatformNotReady, with_fix(&whpx)),
            None => Ok(()),
        }
    }

    /// What a readiness refresh does while the machine is reachable.
    async fn probe_again(&self, signal: Option<&AbortSignal>) -> rt::Result<()> {
        self.probe_box(signal).await?;
        if self.layout.borrow().is_some() {
            self.refresh_installed().await?;
        }
        if let Some(agent) = self.agent()
            && !agent.check().await
        {
            let _ = agent.ensure(signal).await;
        }
        Ok(())
    }

    async fn probe_box(&self, signal: Option<&AbortSignal>) -> rt::Result<WindowsAndroidProbe> {
        let options = PowerShellOptions { timeout_ms: Some(PROBE_MS), signal: signal.cloned(), ..Default::default() };
        let value = run_power_shell(&link_fn(&self.deps), WIN_PROBE_SCRIPT, options).await?;
        let probe = parse_windows_probe(&json::stringify(&value))?;
        let before = self.own.probe.borrow().is_some().then(|| self.problems());
        self.own.probe.replace(Some(probe.clone()));
        self.sampled_at.replace(Some(rt::date::now_iso()));
        if probe.free_mem_bytes.is_some() {
            self.mem_available.set(probe.free_mem_bytes);
        }
        if self.layout.borrow().is_none()
            && let Some(root) = probe.root.as_ref().filter(|root| !root.is_empty())
        {
            self.layout.replace(Some(Rc::new(android_layout_at(root))));
        }
        let layout = self.layout.borrow().clone();
        if let Some(layout) = layout {
            let options = WindowsAndroidEnvOptions { root: layout.devices.clone(), adb_port: adb_server_port(&layout.devices) };
            self.env.replace(Some(build_windows_android_env(&layout, &probe, &options)));
            self.read_tool_versions().await?;
        }
        if before.is_some_and(|before| before != self.problems()) {
            self.emit_change();
        }
        Ok(probe)
    }

    fn is_installed(&self, id: WindowsArtifactId) -> bool {
        self.own.installed.borrow().get(&id) == Some(&true)
    }

    /// Which pinned archives are in place (their pin file and marker file).
    async fn refresh_installed(&self) -> rt::Result<()> {
        let root = self.layout()?.devices.clone();
        for artifact in WINDOWS_ANDROID_ARTIFACTS {
            let dest = posix::join(&[&root, artifact.dest]);
            let pin = self.x.read_text(&posix::join(&[&dest, ".orq-pin"])).await?.unwrap_or_default();
            let mut ok = str16::trim(&pin).to_lowercase() == artifact.sha256 && self.x.exists(&posix::join(&[&dest, artifact.check])).await?;
            if ok && artifact.id == WindowsArtifactId::Emulator {
                ok = self.x.exists(&posix::join(&[&dest, "package.xml"])).await?;
            }
            self.own.installed.borrow_mut().insert(artifact.id, ok);
        }
        Ok(())
    }

    async fn install_artifact(&self, artifact: &WindowsArtifact, signal: &AbortSignal, percent: i64) -> rt::Result<()> {
        let layout = self.layout()?;
        let step = format!("win:{}", artifact.id);
        let label = format!("Installing {} {}", artifact.label, artifact.version);
        self.work_on(&step);
        let size = artifact.size.filter(|size| *size != 0).map(|size| format!("{} MB", num::round(size as f64 / 1e6)));
        self.step(&step, &label, DeviceHostProgressState::Running, percent, size.as_deref());
        self.set_detail(&format!("{label}…"));
        let dest = posix::join(&[&layout.devices, artifact.dest]);
        let env = [
            ("ORQ_URL", artifact.url.to_string()),
            ("ORQ_SHA256", artifact.sha256.to_string()),
            ("ORQ_ZIP", windows_artifact_zip(&layout, artifact)),
            ("ORQ_DEST", dest.clone()),
            ("ORQ_INNER", artifact.inner.to_owned()),
            ("ORQ_CHECK", artifact.check.replace('/', "\\")),
        ];
        let options = PowerShellOptions {
            env: Some(env.into_iter().map(|(name, value)| (name.to_owned(), value)).collect()),
            timeout_ms: Some(ARTIFACT_MS),
            signal: Some(signal.clone()),
            session: None,
        };
        let value = run_power_shell(&link_fn(&self.deps), WIN_INSTALL_ARCHIVE_SCRIPT, options).await?;
        if value.get("ok") != Some(&Value::Bool(true)) {
            let why = value.get("error").and_then(Value::as_str).unwrap_or("no reason given");
            return refuse(Code::PlatformNotReady, format!("{label} on {} failed: {why}", self.deps.label));
        }
        if artifact.id == WindowsArtifactId::Emulator {
            self.x.write_text(&posix::join(&[&dest, "package.xml"]), WINDOWS_EMULATOR_PACKAGE_XML, None).await?;
        }
        self.own.installed.borrow_mut().insert(artifact.id, true);
        let cached = value.get("cached") == Some(&Value::Bool(true));
        self.step(&step, &label, DeviceHostProgressState::Done, percent, cached.then_some("Already there"));
        Ok(())
    }

    /// The pinned npm tools: the shipped lockfile, `npm ci --ignore-scripts` with the pinned Node, then the native prebuilds.
    async fn install_tools(&self, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        self.work_on("tools");
        let label = "Installing the device tools";
        self.step("tools", label, DeviceHostProgressState::Running, 48, None);
        self.set_detail(&format!("{label}…"));
        write_box_tool_locks(&*self.link()?, &layout.tools).await?;
        let node = windows_node_path(&layout.devices);
        let on_line = self.line_reporter("tools", label);
        let within = |cwd: &str| ExecOptions { cwd: Some(cwd.to_owned()), on_line: Some(on_line.clone()), ..self.limits(Some(signal), INSTALL_MS) };
        let npm = windows_npm_cli(&layout.devices);
        let args: Vec<&str> = std::iter::once(npm.as_str()).chain(NPM_CI_ARGS.iter().copied()).collect();
        let result = self.exec(&node, &args, within(&layout.tools)).await?;
        if result.exit_code == 0 {
            for (package, prebuild) in NATIVE_PREBUILDS {
                let dir = posix::join(&[&layout.tools, package]);
                if !self.x.exists(&dir).await? {
                    continue;
                }
                let script = posix::join(&[&layout.tools, prebuild.script]);
                let args: Vec<&str> = std::iter::once(script.as_str()).chain(prebuild.args.iter().copied()).collect();
                let built = self.exec(&node, &args, within(&dir)).await?;
                if built.exit_code != 0 {
                    on_line(&format!(
                        "warning: the prebuilt binary of {} was not installed ({}); the hub fetches it when WebRTC is first used.",
                        package.replacen("node_modules/", "", 1),
                        or_exit(last_line(&built), built.exit_code)
                    ));
                }
            }
        }
        self.read_tool_versions().await?;
        if result.exit_code != 0 || !self.tools_current() {
            return refuse(Code::PlatformNotReady, format!("{label} on {} failed: {}", self.deps.label, failure_of(&result)));
        }
        self.step("tools", label, DeviceHostProgressState::Done, 50, None);
        Ok(())
    }

    /// An AVD for every configured profile, with the Windows guest RAM (outdated ones made again while none of their instances runs).
    async fn ensure_avds(&self, signal: &AbortSignal) -> rt::Result<()> {
        for profile in self.profiles() {
            match self.avd_usable(&profile).await? {
                AvdUse::Usable => continue,
                AvdUse::Outdated if self.instances_of(&profile.id) > 0 => continue,
                _ => {}
            }
            self.work_on("avds");
            let label = format!("Creating the {} emulator", profile.label);
            self.step("avds", &label, DeviceHostProgressState::Running, 52, None);
            let (host, signal, id) = (self.rc(), signal.clone(), profile.id.clone());
            self.queue.run(&id, async move { host.create_avd(&profile, &signal).await }).await?;
            self.step("avds", &label, DeviceHostProgressState::Done, 58, None);
        }
        Ok(())
    }

    /// The AVD is current (its marker names this config) and has the Windows guest RAM.
    async fn avd_usable(&self, profile: &DeviceProfile) -> rt::Result<AvdUse> {
        let layout = self.layout()?;
        match box_avd_state(&*self.x, &layout.avd, profile).await? {
            BoxAvdState::Missing => return Ok(AvdUse::Missing),
            BoxAvdState::Outdated => return Ok(AvdUse::Outdated),
            _ => {}
        }
        let config = self.x.read_text(&posix::join(&[&avd_dir(&layout.avd, &profile.id), "config.ini"])).await?.unwrap_or_default();
        Ok(if has_windows_avd_ram(&config) { AvdUse::Usable } else { AvdUse::Outdated })
    }

    async fn create_avd(&self, profile: &DeviceProfile, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        let deps = CreateAvdDeps { exec: self.x.exec(), env: self.env(), executor: Some(self.x.clone()) };
        create_avd(&sdk_paths(&layout), profile, &deps, signal).await?;
        let config_path = posix::join(&[&avd_dir(&layout.avd, &profile.id), "config.ini"]);
        let config = self.x.read_text(&config_path).await?.unwrap_or_default();
        self.x.write_text(&config_path, &patch_windows_avd_config(&config), None).await
    }

    fn desktop_session(&self) -> bool {
        (self.deps.connection)().is_some_and(|link| link.capabilities().iter().any(|capability| capability.as_str() == "desktop-session"))
    }

    /// The GPU of the last probe hardware modes can use.
    fn host_gpu(&self) -> Option<WindowsGpuAdapter> {
        self.own.probe.borrow().as_ref().and_then(|probe| windows_host_gpu(&probe.gpus).cloned())
    }

    /// The modes a golden made now tries, best first.
    async fn gpu_plan(&self) -> rt::Result<Vec<WindowsGpuAttempt>> {
        let input = WindowsGpuPlanInput {
            desktop_session: self.desktop_session(),
            gpu: self.host_gpu(),
            failed: read_gpu_failures(self.state_extra.borrow().get(GPU_FAILED_KEY)),
            emulator_revision: None,
        };
        Ok(windows_gpu_plan(&WindowsGpuPlanInput { emulator_revision: self.emulator_revision().await?, ..input }))
    }

    /// Remembers the GPU mode of the first profile's golden snapshot.
    fn note_golden(&self, profile: &DeviceProfile, gpu: &str) {
        if self.profiles().first().is_some_and(|first| first.id == profile.id) {
            self.own.golden_gpu.replace(Some(gpu.to_owned()));
        }
    }

    async fn ensure_golden_now(&self, profile: &DeviceProfile, signal: &AbortSignal, on_progress: ProgressFn) -> rt::Result<Option<BoxGolden>> {
        let layout = self.layout()?;
        if self.avd_usable(profile).await? != AvdUse::Usable {
            if self.instances_of(&profile.id) > 0 {
                return Ok(None);
            }
            on_progress(creating_avd(profile));
            self.create_avd(profile, signal).await?;
        }
        let revision = self.emulator_revision().await?;
        let state = box_avd_state(&*self.x, &layout.avd, profile).await?;
        if let Some(found) = box_golden(&*self.x, &layout.avd, profile, state, revision.as_deref()).await? {
            self.note_golden(profile, &found.gpu);
            return Ok(Some(found));
        }
        if self.instances_of(&profile.id) > 0 {
            return Ok(None);
        }
        let gpu = self.host_gpu();
        let worked = try_gpu_modes(
            &self.gpu_plan().await?,
            async |attempt| {
                clear_golden(&layout.avd, &profile.id, Some(&*self.x)).await?;
                let check_render = attempt.hardware.then(|| self.hardware_check(attempt.gpu));
                self.make_golden(profile, attempt.gpu.as_str(), check_render, signal, on_progress.clone()).await
            },
            async |attempt, failed| {
                if attempt.gpu == WINDOWS_SOFTWARE_GPU_MODE {
                    return Ok(());
                }
                let signature = gpu.as_ref().filter(|_| failed).map(|gpu| windows_gpu_signature(gpu, revision.as_deref()));
                self.remember_gpu(attempt.gpu, signature).await;
                if failed {
                    self.warn(format!(
                        "golden {} on {}: -gpu {} ({} session) failed; it is skipped for this GPU and emulator",
                        profile.id, self.id, attempt.gpu, attempt.session
                    ));
                }
                Ok(())
            },
            signal,
        )
        .await?;
        let golden = self.write_golden_marker(profile, worked.gpu.as_str(), revision.as_deref()).await?;
        self.note_golden(profile, worked.gpu.as_str());
        let made = format!("[devices] golden {} on {}: made with -gpu {} ({} session)", profile.id, self.id, worked.gpu, worked.session);
        self.deps.logger.info(&made);
        self.emit_change();
        Ok(Some(golden))
    }

    fn hardware_check(&self, gpu: WindowsGpuMode) -> CheckRenderFn {
        let host = self.rc();
        Rc::new(move |serial, signal| {
            let host = host.clone();
            Box::pin(async move { host.check_hardware_render(&serial, &signal, gpu).await })
        })
    }

    /// A hardware mode must render on the GPU: the emulator falls back to a software rasterizer (SwiftShader, Microsoft's WARP)
    /// silently.
    async fn check_hardware_render(&self, serial: &str, signal: &AbortSignal, gpu: WindowsGpuMode) -> rt::Result<()> {
        let adb = adb_path(&self.layout()?.sdk);
        let dump = self.exec(&adb, &["-s", serial, "shell", "dumpsys SurfaceFlinger"], self.limits(Some(signal), 30_000)).await?;
        // The emulator's stdout and stderr logs (Start-Process keeps them apart).
        let log_path = self.emulators.borrow().get(serial).map(|record| record.log_path.clone()).filter(|path| !path.is_empty());
        let log = match log_path {
            Some(path) => read_emulator_log(&*self.x, &path).await?,
            None => String::new(),
        };
        if windows_renders_in_software(stdout_of(&dump), &log) == Some(true) {
            return Err(Error::new(format!("-gpu {gpu} rendered in software (the emulator did not reach this GPU)")));
        }
        Ok(())
    }

    /// Remember (with a signature) or forget (`None`) a hardware mode's failure, in the machine's state file.
    async fn remember_gpu(&self, mode: WindowsGpuMode, signature: Option<String>) {
        {
            let mut extra = self.state_extra.borrow_mut();
            let mut failures = read_gpu_failures(extra.get(GPU_FAILED_KEY));
            if failures.get(&mode) == signature.as_ref() {
                return;
            }
            match signature {
                Some(signature) => failures.insert(mode, signature),
                None => failures.shift_remove(&mode),
            };
            if failures.is_empty() {
                extra.shift_remove(GPU_FAILED_KEY);
            } else {
                let failures = failures.into_iter().map(|(mode, signature)| (mode.to_string(), Value::String(signature))).collect();
                extra.insert(GPU_FAILED_KEY.to_owned(), Value::Object(failures));
            }
        }
        self.persist_state().await;
    }
}

// Internals
impl BoxWindowsAndroidHost {
    fn machine_name(&self) -> String {
        let name = (self.deps.record)().and_then(|record| record.machine_name.clone()).filter(|name| !name.is_empty());
        name.unwrap_or_else(|| "Your Windows machine".to_owned())
    }

    /// What renders the emulators, or what will.
    fn graphics(&self) -> String {
        let gpu = self.host_gpu();
        let name = gpu.as_ref().map_or("The GPU", |gpu| &gpu.name);
        let golden = self.own.golden_gpu.borrow().clone().filter(|mode| !mode.is_empty());
        match (golden.as_deref().map(WindowsGpuMode::from_name), &gpu) {
            (Some(Some(WINDOWS_HOST_GPU_MODE)), _) => {
                let without = if self.desktop_session() { "" } else { "; it is not available now, so devices start cold without it" };
                format!("{name} through the desktop session (-gpu host){without}")
            }
            (Some(Some(WindowsGpuMode::AngleIndirect)), _) => format!("{name} through Direct3D (ANGLE)"),
            (Some(_), _) => "Software rendering (SwiftShader)".to_owned(),
            (None, Some(gpu)) => {
                let tried = if self.desktop_session() { "" } else { " (no desktop session: -gpu host is not tried)" };
                format!("{}; the mode is chosen when the first device is prepared{tried}", gpu.name)
            }
            (None, None) => "No GPU found: software rendering".to_owned(),
        }
    }
}

fn emulator_launch(how: WindowsLeaseLaunch) -> EmulatorLaunch {
    EmulatorLaunch { gpu: Some(how.gpu), snapshot: how.snapshot, cold_boot: how.cold_boot, ..Default::default() }
}

/// A problem's message and its fix, in one line.
fn with_fix(problem: &MachineProblem) -> String {
    str16::trim(&format!("{} {}", problem.message, problem.fix.as_deref().unwrap_or_default())).to_owned()
}

fn gib(bytes: Option<i64>) -> String {
    bytes.map_or_else(|| "unknown".to_owned(), |bytes| format!("{} GB", num::to_fixed(bytes as f64 / 1024_f64.powi(3), 1)))
}

#[cfg(test)]
#[path = "win32_android_host_test.rs"]
mod win32_android_host_test;
