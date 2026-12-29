//! Port of apps/daemon/src/devices/hosts/box/android-host.ts: one Linux box device host running Android emulators,
//! a rented Blacksmith x64 Linux runner (`kind: "box"`, box purpose `device-host`, its `devices` setup step) or an owner's own
//! Linux machine with KVM marked for devices (`kind: "byo"`). The same Android modules as the local host (`devices/android/*`,
//! `toolchain/android_sdk.rs`) run in the box through its [`DeviceExecutor`] (`android_executor.rs`: `BoxConnection` exec, `setsid`
//! detached processes with log files, files, `/proc`).
//!
//! Preparing ([`BoxAndroidHost::prepare`]; idempotent, reuses what runs):
//! 1. probe (Node ≥ 22, KVM (the record's `kvm: false` or no usable `/dev/kvm` fails at once), ffmpeg, Java, sudo); reattach to what the
//!    box's state file (`android-host.json`) records;
//! 2. ffmpeg with libx264 (`sudo apt-get install` when missing and sudo works);
//! 3. the pinned tools in the box (from the shipped lockfile; skipped when the cache restored them);
//! 4. the SDK, system image and the profiles' AVDs (skipped when the cache restored them);
//! 5. the first profile's golden snapshot `orq-golden` (the cache's, or made here: cold boot, settle, guest settings, dp cutout, named
//!    save; GPU modes tried in order, the working one recorded. An own machine with a usable GPU and an X display it can open tries
//!    `-gpu host` first (launched with that `DISPLAY`), and a `host` boot that fails, renders in software or draws a blank screen while a
//!    software mode works is remembered in `android-host.json` for that GPU and emulator, so later goldens go straight to those);
//! 6. the hub (detached through `hub-launcher.mjs`, uploaded; `--require-token`, the token read from its 0600 state file in the box,
//!    never argv or logs) and the agent-device daemon, both forwarded to this machine; the local 0600 `--config`; agent-device on this
//!    machine.
//!
//! Leases: a read-only instance of the profile's AVD from `orq-golden` with that snapshot's GPU mode; `release` stops it
//! (`adb emu kill` → signals, only to the verified process).
//!
//! An owner's Apple Silicon Mac (`os: Darwin`, host `box:<boxId>:android` beside the Mac's iOS host): the same steps with the Mac's
//! parts (`android_darwin.rs`, `android_executor_darwin.rs`): its own device root, `ps`/`netstat`/`vm_stat` and Node-detached processes
//! instead of `/proc` and `setsid`, Hypervisor.framework instead of KVM, the macOS cmdline-tools and arm64-v8a images, the pinned ffmpeg
//! and JRE when the Mac has none (no sudo), `-gpu host` first on its Metal GPU, and a capacity that counts what the Mac's iOS simulators
//! hold.
use super::android_executor::box_executor;
use super::android_executor_darwin::box_darwin_executor;
use super::android_host_base::{
    BoxAndroidHostBase, BoxAndroidHostBaseDeps, BoxAndroidHostHooks, CheckRenderFn, LaunchProgress, Phase, creating_avd, failure_of, helper_checks, mark_working,
    not_ready, or_exit, readiness_check, refuse, sdk_paths, stdout_of, tool_current,
};
use async_trait::async_trait;
use orq_api_5::api_pkg::{
    ANDROID_SYSTEM_IMAGE, DEVICE_PLATFORM_LABELS, DeviceCapacity, DeviceHostKind, DeviceHostPoolInfo, DeviceHostStatus, DeviceProfile,
    DeviceReadinessCheck, MachineProblem, box_device_host_id,
};
use orq_boxes_github_1::boxes::github::device_cache::DEVICE_TOOL_VERSIONS;
use orq_devices_1::devices::android::emulator::{EmulatorLaunch, KvmMode};
use orq_devices_1::devices::android::env::{AndroidEnvOptions, AndroidLayout, adb_server_port, android_layout_at, build_android_env};
use orq_devices_1::devices::android::exec::ExecOptions;
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::android::readiness::{
    AvdProbe, FfmpegProbe, KvmProbe, ReadinessProbe, SdkPackagesProbe, ToolProbe, evaluate_readiness, fix_actions,
};
use orq_devices_1::devices::android::state::EmulatorRecord;
use orq_devices_1::devices::errors::{DeviceErrorCodeOrGeneric as Code, is_device_error};
use orq_devices_1::devices::host::{DeviceHost, DeviceHostCacheState, DeviceHostProgress, DeviceHostProgressState, DeviceHostState, ProgressFn};
use orq_devices_2::devices::toolchain::android_sdk::{
    CreateAvdDeps, SDK_PACKAGES, SdkDeps, SdkHostPlatform, SdkProgressFn, accept_licenses, adb_path, clear_golden, create_avd, install_cmdline_tools,
    install_sdk_packages, package_installed_on,
};
use orq_devices_2::devices::toolchain::macos::{MacInstallDeps, install_mac_ffmpeg, install_mac_jre};
use orq_devices_2::devices::toolchain::DeviceToolName;
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::{
    ANDROID_PROBE_SCRIPT, AndroidBoxProbe, BOX_EMULATOR_BYTES, BoxAndroidCapacityInput, BoxAvdState, BoxGolden, BoxGoldenSource,
    FFMPEG_INSTALL_SCRIPT, FRAME_BYTES_SCRIPT, HOST_GPU_MODE, HostGpu, android_capacity_basis, android_probe_problems, box_android_capacity,
    box_android_root, box_avd_state, box_base_env, box_golden, box_gpu_modes, gpu_signature, host_render_problem, parse_android_probe,
    usable_host_gpu,
};
use orq_devices_hosts_1::devices::hosts::r#box::remote::{INSTALL_TOOLS_SCRIPT, output_tail, write_box_tool_locks};
use orq_devices_hosts_2::devices::direct::machine_gate::GatePlace;
use orq_devices_hosts_2::devices::hosts::r#box::android_darwin::{
    MAC_ANDROID_PROBE_SCRIPT, MAC_ANDROID_SYSTEM_IMAGE, MacAndroidCapacityInput, MacAndroidProbe, mac_android_blocker, mac_android_capacity,
    mac_android_capacity_basis, mac_android_checks, mac_android_root, mac_base_env, mac_basics_detail, mac_profile, mac_unchecked_checks,
    parse_mac_android_probe,
};
use orq_devices_hosts_2::devices::hosts::r#box::host::{DEADLINE_MARGIN_MS, provisioning_detail};
use orq_devices_hosts_2::devices::hosts::r#box::problems::{UnreachableOs, unreachable_problem};
use orq_devices_hosts_2::devices::hosts::r#box::shared_load::{MachineDeviceLoad, NO_LOAD};
use rt::abort::AbortSignal;
use rt::json::Value;
use rt::path::posix;
use rt::time::now_ms;
use rt::{Env, Error, LocalBoxFuture, Promise, num};
use std::cell::{Cell, RefCell};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

// Command and polling deadlines.
const COMMAND_MS: i64 = 2 * 60_000;
const INSTALL_MS: i64 = 15 * 60_000;
/// The SDK and system image download and install.
const SDK_MS: i64 = 45 * 60_000;

rt::string_enum! {
    /// [`BoxAndroidHostDeps::os`].
    pub enum BoxAndroidOs {
        Linux = "linux",
        Darwin = "darwin",
    }
}

/// What [`BoxAndroidHost::new`] needs.
#[derive(Clone)]
pub struct BoxAndroidHostDeps {
    pub base: BoxAndroidHostBaseDeps,
    /// `Box` or `Byo`.
    pub kind: DeviceHostKind,
    /// Rented hosts: destroy the box.
    pub destroy_box: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<()>>>>,
    /// The machine's OS: `Darwin` is an owner's Apple Silicon Mac (arm64-v8a, Hypervisor.framework); absent: Linux.
    pub os: Option<BoxAndroidOs>,
    /// Its host id (absent: `box:<boxId>`; a Mac's Android host is `box:<boxId>:android`).
    pub host_id: Option<String>,
    /// What the machine's other device host holds now (a Mac's iOS simulators); absent: nothing else runs there.
    pub sibling_load: Option<Rc<dyn Fn() -> MachineDeviceLoad>>,
}

/// What prepare found restored (the device-host workflow restores the device caches before `orq-agent` starts).
#[derive(Clone, Copy)]
struct CacheFinding {
    tools: bool,
    sdk: bool,
    golden: bool,
}

/// What the probe found: a Mac's holds more. Derefs to what both have.
#[derive(Clone)]
enum HostProbe {
    Linux(AndroidBoxProbe),
    Mac(MacAndroidProbe),
}
impl Deref for HostProbe {
    type Target = AndroidBoxProbe;
    fn deref(&self) -> &AndroidBoxProbe {
        match self {
            Self::Linux(probe) => probe,
            Self::Mac(probe) => probe,
        }
    }
}
impl DerefMut for HostProbe {
    fn deref_mut(&mut self) -> &mut AndroidBoxProbe {
        match self {
            Self::Linux(probe) => probe,
            Self::Mac(probe) => probe,
        }
    }
}

/// What only this kind of host keeps.
pub struct BoxAndroidHostState {
    kind: DeviceHostKind,
    destroy_box: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<()>>>>,
    os: Option<BoxAndroidOs>,
    sibling_load: Option<Rc<dyn Fn() -> MachineDeviceLoad>>,
    probe: RefCell<Option<HostProbe>>,
    readiness_probe: RefCell<Option<ReadinessProbe>>,
    cache: Cell<Option<CacheFinding>>,
}

/// A box's Android emulators.
pub type BoxAndroidHost = BoxAndroidHostBase<BoxAndroidHostState>;
impl BoxAndroidHost {
    /// Nothing runs in the box before [`Self::prepare`].
    pub fn new(deps: BoxAndroidHostDeps) -> Rc<Self> {
        let BoxAndroidHostDeps { base, kind, destroy_box, os, host_id, sibling_load } = deps;
        let id = host_id.unwrap_or_else(|| box_device_host_id(&base.box_id));
        let own = BoxAndroidHostState {
            kind,
            destroy_box,
            os,
            sibling_load,
            probe: RefCell::default(),
            readiness_probe: RefCell::default(),
            cache: Cell::new(None),
        };
        Self::create(id, base, own, |link, _| if os == Some(BoxAndroidOs::Darwin) { box_darwin_executor(link) } else { box_executor(link) })
    }

    /// An owner's Apple Silicon Mac (not Linux).
    fn mac(&self) -> bool {
        self.own.os == Some(BoxAndroidOs::Darwin)
    }

    /// Whether its box's time limit is near: no new lease is placed on it.
    pub fn draining(&self) -> bool {
        let deadline = (self.deps.record)().and_then(|record| record.deadline_at.clone().flatten()).filter(|deadline| !deadline.is_empty());
        deadline.and_then(|deadline| rt::date::parse_ms(&deadline)).is_some_and(|at| at - now_ms() < DEADLINE_MARGIN_MS)
    }
}
#[async_trait(?Send)]
impl BoxAndroidHostHooks for BoxAndroidHost {
    const BOOT_MS: i64 = 5 * 60_000;
    const GOLDEN_BOOT_MS: i64 = 4 * 60_000;
    const START_SERVER_MS: i64 = 30_000;
    const SAMPLE_MS: i64 = 15_000;
    const PID_POLL_MS: i64 = 300;
    const KILL_SERVER_MS: i64 = 10_000;
    const PLACE: &'static str = "host";
    const EMULATOR_BYTES: f64 = BOX_EMULATOR_BYTES;

    fn host_kind(&self) -> DeviceHostKind {
        self.own.kind
    }
    fn host_state(&self) -> DeviceHostState {
        let state = |status, detail: String| DeviceHostState { status, detail: Some(detail) };
        if !(self.deps.settings)().android.enabled {
            return state(DeviceHostStatus::Disabled, format!("{} is off in Settings → Devices.", DEVICE_PLATFORM_LABELS.android));
        }
        let Some(record) = (self.deps.record)().filter(|record| !matches!(record.state.as_str(), "destroyed" | "destroying" | "destroy-failed")) else {
            return state(DeviceHostStatus::Stopping, "The host is being torn down.".to_owned());
        };
        if record.state == "pairing" {
            return state(DeviceHostStatus::NeedsSetup, "Pair this machine first (Settings → Ephemeral AI VMs).".to_owned());
        }
        let phase = self.phase.get();
        if record.state == "provisioning" && phase != Phase::Preparing {
            return state(DeviceHostStatus::Starting, provisioning_detail(&record));
        }
        if !self.connected() {
            let offline = if self.is_byo() { "Your machine is offline (its orq-agent is not connected)." } else { "Reconnecting to the host…" };
            return state(DeviceHostStatus::Unreachable, offline.to_owned());
        }
        self.phase_state()
    }
    async fn refresh_host(&self, signal: Option<&AbortSignal>) {
        if self.connected()
            && self.phase.get() != Phase::Preparing
            && self.layout.borrow().is_some()
            && let Err(error) = self.probe_again(signal).await
        {
            self.warn(format!("probing {} failed {}", self.id, error.message()));
        }
    }
    fn host_capacity(&self) -> DeviceCapacity {
        let used = self.leased_count();
        let probe = self.own.probe.borrow().clone();
        let Some(probe) = probe.filter(|_| (self.deps.settings)().android.enabled) else {
            return DeviceCapacity { used, total: 0, basis: None };
        };
        let probed_at = self.sampled_at.borrow().clone().unwrap_or_else(rt::date::now_iso);
        let basis = match &probe {
            HostProbe::Mac(probe) => mac_android_capacity_basis(probe, self.mem_available.get(), &probed_at),
            HostProbe::Linux(probe) => android_capacity_basis(probe, self.mem_available.get(), &probed_at),
        };
        DeviceCapacity { used, total: self.capacity_total(), basis: Some(basis) }
    }
    /// An own machine's environment problems, each with its fix: what its probe found, and being asleep or offline.
    fn host_problems(&self) -> Vec<MachineProblem> {
        if !self.is_byo() {
            return Vec::new();
        }
        let machine = self.machine_name();
        if !self.connected() && (self.deps.record)().is_some_and(|record| record.state == "ready") {
            return vec![unreachable_problem(&machine, if self.mac() { UnreachableOs::Macos } else { UnreachableOs::Linux })];
        }
        let gate = self.deps.direct_gate.as_ref().map(|gate| gate.problems()).unwrap_or_default();
        // A Mac's environment problems (Xcode, developer mode) are its iOS host's; what stops Android there is a readiness check.
        if self.mac() {
            return gate;
        }
        let mut problems = self.own.probe.borrow().as_ref().map(|probe| android_probe_problems(probe, &machine)).unwrap_or_default();
        problems.extend(gate);
        problems
    }
    /// Near its time limit a rented host drains: no new lease is placed on it.
    fn host_pool(&self) -> Option<DeviceHostPoolInfo> {
        self.draining().then_some(DeviceHostPoolInfo { draining: true, warm: false, idle_since: None, drain_reason: None })
    }
    /// Whether the device caches the box workflow restored covered this host (tools, SDK and system image, the first profile's AVD and
    /// golden snapshot): `Miss` when any had to be built here. Own machines have no cache.
    fn host_cache_state(&self) -> Option<DeviceHostCacheState> {
        Some(match self.own.cache.get() {
            Some(cache) if self.own.kind != DeviceHostKind::Byo => {
                if cache.tools && cache.sdk && cache.golden {
                    DeviceHostCacheState::Hit
                } else {
                    DeviceHostCacheState::Miss
                }
            }
            _ => DeviceHostCacheState::Unknown,
        })
    }
    async fn destroy_host(&self) -> rt::Result<()> {
        let Some(destroy_box) = &self.own.destroy_box else {
            return refuse(Code::InvalidArgument, format!("{} is your own machine: it is never destroyed.", self.deps.label));
        };
        destroy_box().await
    }
    async fn prepare_steps(&self, signal: &AbortSignal) -> rt::Result<()> {
        use DeviceHostProgressState::{Done, Running, Skipped};
        let basics = if self.mac() { "hvf" } else { "kvm" };
        self.step(basics, "Checking the host", Running, 2, None);
        let mut probe = self.probe_box(Some(signal)).await?;
        self.require_basics(&probe)?;
        let layout = self.layout()?;
        let detail = match &probe {
            HostProbe::Mac(probe) => mac_basics_detail(probe),
            HostProbe::Linux(probe) => format!(
                "Node {}, KVM {}, {} CPUs",
                probe.node_version.as_deref().unwrap_or("null"),
                if probe.kvm == KvmProbe::Sg { "through the kvm group" } else { "available" },
                probe.cpus
            ),
        };
        self.step(basics, "Checking the host", Done, 5, Some(&detail));
        self.x.mkdir(&layout.devices, Some(0o700)).await?;
        for dir in [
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
        ] {
            self.x.mkdir(dir, None).await?;
        }
        self.x.mkdir(&layout.runtime, Some(0o700)).await?;
        self.reattach().await?;
        let mut finding = CacheFinding { tools: true, sdk: true, golden: true };

        if probe.ffmpeg != FfmpegProbe::Libx264 {
            if self.mac() {
                self.install_mac_ffmpeg(&mut probe, signal).await?;
            } else {
                self.install_ffmpeg(&mut probe, signal).await?;
            }
        }

        if self.tools_current() {
            self.step("tools", "Device tools", Skipped, 20, Some("Already installed"));
        } else {
            finding.tools = false;
            self.install_tools(signal).await?;
        }
        self.seed_scrcpy_server(signal).await?;

        finding.sdk = self.ensure_sdk(&mut probe, signal).await?;
        self.ensure_avds(&mut probe, signal).await?;

        if let Some(first) = self.profiles().into_iter().next() {
            finding.golden = self.prepare_golden(first, signal).await?.is_some_and(|golden| golden.source == BoxGoldenSource::Cache);
        }
        self.own.cache.set(Some(finding));
        Ok(())
    }
    /// The profile's usable golden snapshot, made here when missing (its AVD made first). `None` when it cannot be made now (instances
    /// of an older AVD run): the lease then boots cold.
    fn ensure_golden(&self, profile: DeviceProfile, signal: &AbortSignal, on_progress: ProgressFn) -> Promise<rt::Result<Option<BoxGolden>>> {
        let (host, signal, id) = (self.rc(), signal.clone(), profile.id.clone());
        self.queue.run(&id, async move { host.ensure_golden_now(&profile, &signal, on_progress).await })
    }
    fn checks(&self) -> Vec<DeviceReadinessCheck> {
        let evaluated = self.own.readiness_probe.borrow().as_ref().map(evaluate_readiness);
        let mut checks = match evaluated {
            Some(evaluated) => {
                let checks = match &*self.own.probe.borrow() {
                    Some(HostProbe::Mac(probe)) => mac_android_checks(&evaluated, probe),
                    _ => evaluated,
                };
                let sdk = |check: DeviceReadinessCheck| {
                    let fix_action_id = check.fix_action_id.filter(|fix| !fix.is_empty()).map(|_| fix_actions::SDK.to_owned());
                    DeviceReadinessCheck { fix_action_id, ..check }
                };
                checks.into_iter().map(sdk).collect()
            }
            None if self.mac() => mac_unchecked_checks(),
            None => vec![
                readiness_check("kvm", "Hardware virtualization (/dev/kvm)", false, "Not checked yet", None),
                readiness_check("node", "Node.js 22 or newer", false, "Not checked yet", None),
            ],
        };
        checks.extend(helper_checks(self.local_cli.borrow().is_some(), self.hub().as_deref(), self.agent().as_deref()));
        mark_working(checks, self.working.borrow().as_deref())
    }
    /// From the probe: CPUs, free memory, and on an own machine its free disk too (rented runners have room to spare); on a Mac what its
    /// simulators hold too.
    fn capacity_total(&self) -> i64 {
        let running = self.emulators.borrow().values().filter(|record| !record.golden).count() as i64;
        let mem_available_bytes = self.mem_available.get();
        if self.mac() {
            let ios = self.own.sibling_load.as_ref().map_or(NO_LOAD, |load| load());
            let probe = self.own.probe.borrow();
            let probe = probe.as_ref().and_then(|probe| if let HostProbe::Mac(probe) = probe { Some(probe) } else { None });
            return mac_android_capacity(&MacAndroidCapacityInput {
                cpus: probe.map_or(1, |probe| probe.cpus),
                host_bytes: probe.and_then(|probe| probe.mem_total_bytes),
                mem_available_bytes,
                free_disk_bytes: probe.and_then(|probe| probe.disk_free_bytes),
                running,
                ios,
            });
        }
        let probe = self.own.probe.borrow();
        box_android_capacity(&BoxAndroidCapacityInput {
            cpus: probe.as_ref().map_or(1, |probe| probe.cpus),
            mem_available_bytes,
            running,
            free_disk_bytes: probe.as_ref().filter(|_| self.is_byo()).and_then(|probe| probe.disk_free_bytes),
        })
    }
    fn kvm_mode(&self) -> KvmMode {
        if self.own.probe.borrow().as_ref().is_some_and(|probe| probe.kvm == KvmProbe::Sg) { KvmMode::Sg } else { KvmMode::Direct }
    }
    /// A profile as this host runs it (a Mac: its arm64-v8a image).
    fn host_profile(&self, profile: &DeviceProfile) -> DeviceProfile {
        if self.mac() { mac_profile(profile) } else { profile.clone() }
    }
    /// The SDK / AVD / tool part of readiness, from the box.
    async fn refresh_status(&self) -> rt::Result<()> {
        let (probe, layout) = (self.own.probe.borrow().clone(), self.layout.borrow().clone());
        let (Some(probe), Some(layout)) = (probe, layout) else { return Ok(()) };
        let installed = |id: &'static str| package_installed_on(&*self.x, &layout.sdk, id);
        let revision = self.emulator_revision().await?;
        let mut avds = Vec::new();
        for profile in self.profiles() {
            let state = box_avd_state(&*self.x, &layout.avd, &profile).await?;
            let golden = match state {
                BoxAvdState::Missing => None,
                state => box_golden(&*self.x, &layout.avd, &profile, state, revision.as_deref()).await?,
            };
            avds.push(AvdProbe {
                profile: profile.id,
                label: profile.label,
                created: matches!(state, BoxAvdState::Cache | BoxAvdState::Built),
                snapshot: golden.is_some(),
                outdated: state == BoxAvdState::Outdated,
            });
        }
        let packages = SdkPackagesProbe {
            cmdline_tools: installed("cmdline-tools").await?,
            platform_tools: installed("platform-tools").await?,
            emulator: installed("emulator").await?,
            system_image: installed(self.system_image()).await?,
        };
        let versions = self.tool_versions.borrow().clone();
        let tools = [DeviceToolName::ExpoDeviceHub, DeviceToolName::AgentDevice].map(|name| ToolProbe {
            name: name.to_string(),
            version: DEVICE_TOOL_VERSIONS[&name].clone(),
            installed: tool_current(versions.as_ref(), name),
        });
        self.own.readiness_probe.replace(Some(ReadinessProbe {
            kvm: probe.kvm.clone(),
            node_version: probe.node_version.clone().unwrap_or_else(|| "none".to_owned()),
            ffmpeg: probe.ffmpeg,
            java: probe.java,
            packages,
            avds,
            tools: tools.into(),
            system_image: self.mac().then(|| self.system_image().to_owned()),
        }));
        self.emit_change();
        Ok(())
    }
    async fn launch_lease(
        &self,
        profile: &DeviceProfile,
        mut golden: Option<BoxGolden>,
        lease_id: &str,
        signal: &AbortSignal,
        progress: &LaunchProgress,
    ) -> rt::Result<EmulatorRecord> {
        // A `host` snapshot renders through the X display it was made with: none now (logged out), boot cold in software.
        if golden.as_ref().is_some_and(|golden| golden.gpu == HOST_GPU_MODE) && self.usable_gpu().is_none() {
            golden = None;
        }
        let gpu = match &golden {
            Some(golden) => golden.gpu.clone(),
            None => self.gpu_modes(self.emulator_revision().await?.as_deref()).first().copied().unwrap_or_default().to_owned(),
        };
        let how = EmulatorLaunch {
            gpu: Some(gpu.clone()),
            snapshot: golden.as_ref().map(|golden| golden.snapshot.clone()),
            cold_boot: golden.is_none(),
            ..Default::default()
        };
        let mut started = self.launch(profile, lease_id, how, signal, progress).await;
        if let Err(error) = &started
            && !signal.aborted()
            && !is_device_error(error)
            && (golden.is_some() || gpu == HOST_GPU_MODE)
        {
            // The snapshot did not load (another emulator build, a broken restore), or the GPU renderer did not start (the display went
            // away): boot it cold, in software instead of on the GPU.
            let retry = if gpu == HOST_GPU_MODE { self.software_gpu_mode() } else { &gpu };
            let from = golden.as_ref().map(|golden| format!(" from {}", golden.snapshot)).unwrap_or_default();
            self.warn(format!(
                "{} on {} did not boot{from} with -gpu {gpu} ({}); booting it cold with -gpu {retry}",
                profile.id,
                self.id,
                error.message()
            ));
            progress("start-device", format!("Starting {} (cold boot)", profile.label));
            let cold = EmulatorLaunch { gpu: Some(retry.to_owned()), cold_boot: true, ..Default::default() };
            started = self.launch(profile, lease_id, cold, signal, progress).await;
        }
        started
    }
    fn node_path(&self) -> String {
        self.own.probe.borrow().as_ref().and_then(|probe| probe.node_path.clone()).unwrap_or_default()
    }
    fn launch_env(&self, gpu: &str) -> Env {
        let host_gpu = if gpu == HOST_GPU_MODE { self.usable_gpu() } else { None };
        let mut env = self.env();
        env.extend(host_gpu.into_iter().flat_map(|gpu| gpu.env));
        env
    }
    fn log_files(&self, log_path: &str) -> Vec<String> {
        vec![log_path.to_owned()]
    }
    async fn emulator_log(&self, log_path: &str) -> rt::Result<String> {
        Ok(self.x.read_text(log_path).await?.unwrap_or_default())
    }
    /// The viewer's direct routes (best effort: without them it streams through the daemon).
    fn hub_started(&self) -> rt::Result<()> {
        if let (Some(gate), Some(probe)) = (&self.deps.direct_gate, &*self.own.probe.borrow()) {
            let layout = self.layout()?;
            let place = GatePlace {
                node_path: self.node_path(),
                root: layout.devices.clone(),
                hub_state_dir: layout.hub_state.clone(),
                env: box_base_env(probe),
            };
            gate.ensure(place).detach();
        }
        Ok(())
    }
}

// Preparing
impl BoxAndroidHost {

    /// Refuses a machine that cannot run emulators.
    fn require_basics(&self, probe: &HostProbe) -> rt::Result<()> {
        let label = &self.deps.label;
        if let HostProbe::Mac(probe) = probe {
            if let Some(blocker) = mac_android_blocker(probe, label) {
                return Err(not_ready(blocker));
            }
            return Ok(());
        }
        if probe.os != "Linux" {
            return refuse(Code::PlatformNotReady, format!("{label} is not a Linux machine: Android emulators need Linux with KVM."));
        }
        let no_kvm = (self.deps.record)().is_some_and(|record| record.kvm == Some(false));
        if no_kvm || matches!(probe.kvm, KvmProbe::Missing | KvmProbe::Denied { .. }) {
            let reason = match &probe.kvm {
                KvmProbe::Denied { detail } => detail.as_str(),
                _ => "it has no usable /dev/kvm (hardware virtualization)",
            };
            return refuse(Code::PlatformNotReady, format!("{label} cannot run Android emulators: {reason}"));
        }
        if probe.node_path.is_none() || probe.node_major.is_none_or(|major| major < 22) {
            let has = probe.node_version.as_ref().filter(|version| !version.is_empty()).map(|version| format!(" (it has {version})"));
            let message = format!("{label} needs Node.js 22 or newer{}: install it there, then try again.", has.unwrap_or_default());
            return refuse(Code::PlatformNotReady, message);
        }
        Ok(())
    }

    /// What a readiness refresh does while the machine is reachable.
    async fn probe_again(&self, signal: Option<&AbortSignal>) -> rt::Result<()> {
        self.probe_box(signal).await?;
        self.refresh_status().await?;
        if let Some(agent) = self.agent()
            && !agent.check().await
        {
            let _ = agent.ensure(signal).await;
        }
        Ok(())
    }

    async fn probe_box(&self, signal: Option<&AbortSignal>) -> rt::Result<HostProbe> {
        let home = self.link()?.sys().home.clone();
        let (root, script) = if self.mac() {
            (mac_android_root(&home), MAC_ANDROID_PROBE_SCRIPT.as_str())
        } else {
            let provider = (self.deps.record)().map_or_else(|| "byo".to_owned(), |record| record.provider.clone());
            (box_android_root(&provider, &home), ANDROID_PROBE_SCRIPT)
        };
        let limits = ExecOptions { signal: signal.cloned(), timeout_ms: Some(COMMAND_MS), ..Default::default() };
        let result = self.exec("/bin/sh", &["-c", script, "probe", &root], limits).await?;
        if result.exit_code != 0 {
            return Err(Error::new(format!("the probe did not run: {}", or_exit(output_tail(&result.stderr, None), result.exit_code))));
        }
        let probe = if self.mac() {
            HostProbe::Mac(parse_mac_android_probe(&result.stdout))
        } else {
            HostProbe::Linux(parse_android_probe(&result.stdout))
        };
        let before = self.own.probe.borrow().is_some().then(|| self.problems());
        self.own.probe.replace(Some(probe.clone()));
        self.sampled_at.replace(Some(rt::date::now_iso()));
        if probe.mem_available_bytes.is_some() {
            self.mem_available.set(probe.mem_available_bytes);
        }
        if before.is_some_and(|before| before != self.problems()) {
            self.emit_change();
        }
        let has_node = probe.node_path.as_ref().is_some_and(|path| !path.is_empty());
        if self.layout.borrow().is_none() && has_node {
            self.layout.replace(Some(Rc::new(android_layout_at(&root))));
        }
        if self.layout.borrow().is_some() && has_node {
            self.build_env(&probe)?;
            self.read_tool_versions().await?;
        }
        Ok(probe)
    }

    /// The tools' environment from the probe (the Mac's after installing its JRE again).
    fn build_env(&self, probe: &HostProbe) -> rt::Result<()> {
        let layout = self.layout()?;
        let base = if self.mac() { mac_base_env(probe) } else { box_base_env(probe) };
        let options = AndroidEnvOptions {
            user: probe.user.clone(),
            node_path: probe.node_path.clone().unwrap_or_default(),
            adb_port: adb_server_port(&layout.devices),
        };
        self.env.replace(Some(build_android_env(&layout, &base, &options)));
        Ok(())
    }

    /// What an install changed of the probe. TS shares one probe object: the host's copy changes with the caller's.
    fn update_probe(&self, probe: &mut HostProbe, change: impl Fn(&mut HostProbe)) {
        change(probe);
        if let Some(current) = &mut *self.own.probe.borrow_mut() {
            change(current);
        }
    }

    /// What the Mac installers need.
    fn mac_install(&self, layout: &AndroidLayout, signal: &AbortSignal) -> MacInstallDeps {
        MacInstallDeps {
            executor: self.x.clone(),
            root: layout.devices.clone(),
            downloads: layout.downloads.clone(),
            env: self.env(),
            signal: signal.clone(),
        }
    }

    /// A Mac without ffmpeg with libx264 on its PATH: the pinned build, in the device root's `ffmpeg/bin` (first on the tools' PATH).
    async fn install_mac_ffmpeg(&self, probe: &mut HostProbe, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        self.work_on("ffmpeg");
        self.step("ffmpeg", "Installing ffmpeg", DeviceHostProgressState::Running, 8, None);
        self.set_detail("Installing ffmpeg…");
        if let Err(error) = install_mac_ffmpeg(&self.mac_install(&layout, signal)).await {
            if signal.aborted() {
                return Err(error);
            }
            return refuse(Code::PlatformNotReady, format!("Installing ffmpeg on {} failed: {}", self.deps.label, error.message()));
        }
        let binary = posix::join(&[&layout.devices, "ffmpeg", "bin", "ffmpeg"]);
        self.update_probe(probe, |probe| {
            probe.ffmpeg = FfmpegProbe::Libx264;
            if let HostProbe::Mac(probe) = probe {
                probe.ffmpeg_path = Some(binary.clone());
            }
        });
        self.step("ffmpeg", "Installing ffmpeg", DeviceHostProgressState::Done, 12, None);
        Ok(())
    }

    /// Java for the SDK tools: there already, or (a Mac) the pinned JRE installed into the device root now; a Linux machine without it
    /// needs the owner (`missing` names the step that needs it).
    async fn ensure_java(&self, probe: &mut HostProbe, signal: &AbortSignal, missing: String) -> rt::Result<()> {
        if probe.java {
            return Ok(());
        }
        if !self.mac() {
            return refuse(Code::PlatformNotReady, missing);
        }
        let layout = self.layout()?;
        let previous = self.working.borrow().clone();
        self.work_on("java");
        self.step("java", "Installing Java", DeviceHostProgressState::Running, 18, None);
        self.set_detail("Installing Java for the Android SDK tools…");
        let home = match install_mac_jre(&self.mac_install(&layout, signal)).await {
            Ok(home) => home,
            Err(error) if signal.aborted() => return Err(error),
            Err(error) => return refuse(Code::PlatformNotReady, format!("Installing Java on {} failed: {}", self.deps.label, error.message())),
        };
        self.update_probe(probe, |probe| {
            probe.java = true;
            probe.java_home = Some(home.clone());
        });
        self.build_env(probe)?;
        self.step("java", "Installing Java", DeviceHostProgressState::Done, 20, None);
        self.working.replace(previous);
        Ok(())
    }

    /// The system image this host's AVDs use (arm64-v8a on a Mac).
    fn system_image(&self) -> &'static str {
        if self.mac() { MAC_ANDROID_SYSTEM_IMAGE.as_str() } else { ANDROID_SYSTEM_IMAGE }
    }

    async fn install_ffmpeg(&self, probe: &mut HostProbe, signal: &AbortSignal) -> rt::Result<()> {
        // Missing ffmpeg is fixable (by the owner without sudo): the host needs setup, it has not failed.
        self.work_on("ffmpeg");
        let label = &self.deps.label;
        if !probe.sudo {
            let message =
                format!("{label} needs ffmpeg with libx264 to stream emulators: install it there (sudo apt install ffmpeg), then try again.");
            return refuse(Code::PlatformNotReady, message);
        }
        self.step("ffmpeg", "Installing ffmpeg", DeviceHostProgressState::Running, 8, None);
        self.set_detail("Installing ffmpeg…");
        let options = ExecOptions {
            signal: Some(signal.clone()),
            timeout_ms: Some(INSTALL_MS),
            on_line: Some(self.line_reporter("ffmpeg", "Installing ffmpeg")),
            ..Default::default()
        };
        let result = self.exec("/bin/sh", &["-c", FFMPEG_INSTALL_SCRIPT], options).await?;
        if result.exit_code != 0 {
            return refuse(Code::PlatformNotReady, format!("Installing ffmpeg on {label} failed: {}", failure_of(&result)));
        }
        self.update_probe(probe, |probe| probe.ffmpeg = FfmpegProbe::Libx264);
        self.step("ffmpeg", "Installing ffmpeg", DeviceHostProgressState::Done, 12, None);
        Ok(())
    }

    async fn install_tools(&self, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        let label = "Installing the device tools";
        self.work_on("tools");
        self.step("tools", label, DeviceHostProgressState::Running, 12, None);
        self.set_detail("Installing the device tools…");
        write_box_tool_locks(&*self.link()?, &layout.tools).await?;
        let mut options = self.limits(Some(signal), INSTALL_MS);
        options.env.get_or_insert_default().insert("TOOLS".to_owned(), layout.tools.clone());
        options.on_line = Some(self.line_reporter("tools", label));
        let result = self.exec("/bin/sh", &["-c", &INSTALL_TOOLS_SCRIPT], options).await?;
        self.read_tool_versions().await?;
        if result.exit_code != 0 || !self.tools_current() {
            return refuse(Code::PlatformNotReady, format!("{label} on {} failed: {}", self.deps.label, failure_of(&result)));
        }
        self.step("tools", label, DeviceHostProgressState::Done, 20, None);
        Ok(())
    }

    /// The SDK packages and system image; resolves whether everything was there already (the cache).
    async fn ensure_sdk(&self, probe: &mut HostProbe, signal: &AbortSignal) -> rt::Result<bool> {
        let layout = self.layout()?;
        let image = self.system_image();
        let host = &self.deps.label;
        let mut missing = Vec::new();
        for id in std::iter::once("cmdline-tools").chain(SDK_PACKAGES).chain([image]) {
            if !package_installed_on(&*self.x, &layout.sdk, id).await? {
                missing.push(id);
            }
        }
        if missing.is_empty() {
            self.step("android-sdk", "Android SDK", DeviceHostProgressState::Skipped, 50, Some("Already installed"));
            return Ok(true);
        }
        let java = format!(
            "{host} needs Java 17 or newer for the Android SDK tools: install it there (sudo apt install openjdk-17-jre-headless), then try again."
        );
        self.ensure_java(probe, signal, java).await?;
        if missing.contains(&"cmdline-tools") && !probe.unzip {
            let how = if self.mac() { "" } else { " (sudo apt install unzip)" };
            return refuse(Code::PlatformNotReady, format!("{host} needs unzip for the Android SDK: install it there{how}, then try again."));
        }
        self.work_on("android-sdk");
        let label = "Installing the Android SDK and system image";
        self.set_detail(&format!("{label}…"));
        let reporting = self.rc();
        let report: SdkProgressFn = Rc::new(move |percent, line| {
            let running = DeviceHostProgress::new("android-sdk", label, DeviceHostProgressState::Running);
            reporting.emit_progress(&DeviceHostProgress {
                log_line: Some(line.to_owned()),
                detail: percent.map(|percent| format!("{percent} %")),
                percent: Some(20.0 + num::round(percent.unwrap_or(0) as f64 / 100.0 * 30.0)),
                ..running
            });
        });
        self.step("android-sdk", label, DeviceHostProgressState::Running, 20, None);
        let deps = SdkDeps {
            exec: self.x.exec(),
            download: self.x.download(),
            env: self.env(),
            downloads: layout.downloads.clone(),
            executor: Some(self.x.clone()),
            platform: self.mac().then_some(SdkHostPlatform::DarwinArm64),
        };
        let signal = AbortSignal::any(&[signal.clone(), AbortSignal::timeout(SDK_MS)]);
        let paths = sdk_paths(&layout);
        install_cmdline_tools(&paths, &deps, &signal, report.clone()).await?;
        accept_licenses(&paths, &deps, &signal).await?;
        let ids: Vec<&str> = SDK_PACKAGES.into_iter().chain([image]).collect();
        install_sdk_packages(&paths, &ids, &deps, &signal, report).await?;
        self.step("android-sdk", label, DeviceHostProgressState::Done, 50, None);
        Ok(false)
    }

    /// An AVD for every configured profile (the cache's are kept; outdated ones of ours are made again while none of their instances
    /// runs).
    async fn ensure_avds(&self, probe: &mut HostProbe, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        for profile in self.profiles() {
            match box_avd_state(&*self.x, &layout.avd, &profile).await? {
                BoxAvdState::Cache | BoxAvdState::Built => continue,
                BoxAvdState::Outdated if self.instances_of(&profile.id) > 0 => continue,
                _ => {}
            }
            let java = format!("{} needs Java 17 or newer to create emulators: install it there, then try again.", self.deps.label);
            self.ensure_java(probe, signal, java).await?;
            self.work_on("avds");
            let label = format!("Creating the {} emulator", profile.label);
            self.step("avds", &label, DeviceHostProgressState::Running, 52, None);
            let (host, signal, id) = (self.rc(), signal.clone(), profile.id.clone());
            self.queue.run(&id, async move { host.create_avd(&profile, &signal).await }).await?;
            self.step("avds", &label, DeviceHostProgressState::Done, 58, None);
        }
        Ok(())
    }

    async fn create_avd(&self, profile: &DeviceProfile, signal: &AbortSignal) -> rt::Result<()> {
        let deps = CreateAvdDeps { exec: self.x.exec(), env: self.env(), executor: Some(self.x.clone()) };
        create_avd(&sdk_paths(&*self.layout()?), profile, &deps, signal).await
    }

    async fn ensure_golden_now(&self, profile: &DeviceProfile, signal: &AbortSignal, on_progress: ProgressFn) -> rt::Result<Option<BoxGolden>> {
        let layout = self.layout()?;
        let mut state = box_avd_state(&*self.x, &layout.avd, profile).await?;
        if matches!(state, BoxAvdState::Missing | BoxAvdState::Outdated) {
            if self.instances_of(&profile.id) > 0 {
                return Ok(None);
            }
            on_progress(creating_avd(profile));
            self.create_avd(profile, signal).await?;
            state = BoxAvdState::Built;
        }
        let revision = self.emulator_revision().await?;
        let found = box_golden(&*self.x, &layout.avd, profile, state, revision.as_deref()).await?;
        if found.is_some() {
            return Ok(found);
        }
        // A snapshot is taken from a writable boot: never while read-only instances of the AVD run.
        if self.instances_of(&profile.id) > 0 {
            return Ok(None);
        }
        let modes = self.gpu_modes(revision.as_deref());
        let host_gpu = self.usable_gpu();
        let (mut failures, mut host_failed) = (Vec::new(), false);
        for gpu in modes {
            clear_golden(&layout.avd, &profile.id, Some(&*self.x)).await?;
            let made = async {
                self.make_golden(profile, gpu, (gpu == HOST_GPU_MODE).then(|| self.hardware_check()), signal, on_progress.clone()).await?;
                if gpu == HOST_GPU_MODE {
                    self.remember_host_gpu(None).await;
                } else if let Some(host_gpu) = host_gpu.as_ref().filter(|_| host_failed) {
                    // `host` failed where a software mode works: later goldens skip it on this GPU and emulator. When no mode works, the
                    // machine has another problem (a full disk, a lost link).
                    self.remember_host_gpu(Some(gpu_signature(host_gpu, revision.as_deref()))).await;
                }
                self.write_golden_marker(profile, gpu, revision.as_deref()).await
            };
            let error = match made.await {
                Ok(golden) => {
                    self.deps.logger.info(&format!("[devices] golden {} on {}: made with -gpu {gpu}", profile.id, self.id));
                    return Ok(Some(golden));
                }
                Err(error) if signal.aborted() => return Err(error),
                Err(error) => error,
            };
            host_failed |= gpu == HOST_GPU_MODE;
            failures.push(format!("{gpu}: {}", error.message()));
            self.warn(format!("golden {} on {} with -gpu {gpu} failed: {}", profile.id, self.id, error.message()));
        }
        Err(Error::new(failures.join("; ")))
    }

    /// The GPU `-gpu host` can render on now, from the probe.
    fn usable_gpu(&self) -> Option<HostGpu> {
        self.own.probe.borrow().as_ref().and_then(|probe| usable_host_gpu(&probe.gpu))
    }

    /// The GPU modes a golden made here tries now, best first ([`box_gpu_modes`]).
    fn gpu_modes(&self, emulator_revision: Option<&str>) -> Vec<&'static str> {
        let extra = self.state_extra.borrow();
        let failed = extra.get(GPU_HOST_FAILED_KEY).and_then(Value::as_str);
        box_gpu_modes(self.own.kind, self.usable_gpu().as_ref(), failed, emulator_revision)
    }

    fn hardware_check(&self) -> CheckRenderFn {
        let host = self.rc();
        Rc::new(move |serial, signal| {
            let host = host.clone();
            Box::pin(async move { host.check_hardware_render(&serial, &signal).await })
        })
    }

    /// A `host` golden boot must render on the GPU ([`host_render_problem`]): the emulator silently falls back to SwiftShader for a GPU
    /// it blocklists.
    async fn check_hardware_render(&self, serial: &str, signal: &AbortSignal) -> rt::Result<()> {
        let adb = adb_path(&self.layout()?.sdk);
        let dump = self.exec(&adb, &["-s", serial, "shell", "dumpsys SurfaceFlinger"], self.limits(Some(signal), 30_000)).await?;
        let frame = self.exec(&adb, &["-s", serial, "shell", FRAME_BYTES_SCRIPT], self.limits(Some(signal), 30_000)).await?;
        match host_render_problem(stdout_of(&dump), stdout_of(&frame)) {
            Some(problem) => Err(Error::new(problem)),
            None => Ok(()),
        }
    }

    /// The software GPU mode a `host` lease falls back to.
    fn software_gpu_mode(&self) -> &'static str {
        box_gpu_modes(self.own.kind, None, None, None).first().copied().unwrap_or_default()
    }

    /// Remember (or, with `None`, forget) the GPU and emulator `-gpu host` failed on, in the box's state file.
    async fn remember_host_gpu(&self, signature: Option<String>) {
        {
            let mut extra = self.state_extra.borrow_mut();
            let current = extra.get(GPU_HOST_FAILED_KEY).filter(|value| !value.is_null());
            let next = signature.map(Value::String);
            if current == next.as_ref() {
                return;
            }
            match next {
                Some(next) => extra.insert(GPU_HOST_FAILED_KEY.to_owned(), next),
                None => extra.shift_remove(GPU_HOST_FAILED_KEY),
            };
        }
        self.persist_state().await;
    }
}

/// The state file's key for the GPU and emulator `-gpu host` failed on.
const GPU_HOST_FAILED_KEY: &str = "gpuHostFailed";

// Internals
impl BoxAndroidHost {
    fn is_byo(&self) -> bool {
        self.own.kind == DeviceHostKind::Byo
    }

    /// The machine's own name ("jasper"), for problem messages.
    fn machine_name(&self) -> String {
        let name = (self.deps.record)().and_then(|record| record.machine_name.clone()).filter(|name| !name.is_empty());
        name.unwrap_or_else(|| if self.mac() { "Your Mac" } else { "Your Linux machine" }.to_owned())
    }
}

#[cfg(test)]
#[path = "android_host_test.rs"]
mod android_host_test;
