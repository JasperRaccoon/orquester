//! Port of apps/daemon/src/devices/hosts/vphone/host.ts: a vphone research host, an owner's own Mac (a `byo` box with "Use for
//! device simulators" and "Virtual iPhones (research)" on) running real iOS in vphone-cli VMs. Reached only through its `BoxConnection`.
//!
//! - Readiness (`readiness.rs`) over `exec`; the template can be built as a setup job.
//! - Each lease gets its own machine `orq-<leaseId>`, cloned from the template with a new identity, launched headless and detached with
//!   `--api-listen 127.0.0.1:0` and a host-made `VPHONE_API_TOKEN` in its environment (never argv, never logged), its API port forwarded to
//!   this machine's loopback, and released by `vm stop` + `vm delete --force`.
//! - The token and port of each running machine live in a 0600 file under the devices runtime dir, so a restarted daemon reattaches,
//!   and deletes the machine of a boot it did not finish.
//! - Video and input go through the [`VphoneBridge`] (serve-sim endpoints the panel speaks); agent actions and installs map onto vphoned RPCs
//!   (`agent_actions.rs`).
use super::agent_actions::{VphoneActionTarget, VphoneScreenSize, perform_vphone_action};
use super::bridge::{VphoneBridge, VphoneBridgeDevice, VphoneBridgeOptions};
use super::cli::{
    CREATE_STAGES, RunOptions, VPHONE_BASE_MACHINE, VphoneArgv, VphoneCli, create_stage_index, last_line, line_splitter, machine_name_for_lease,
    parse_api_listen_port, parse_stage_banner, run_in_box,
};
use super::guest_client::{VphoneCallOptions, VphoneGuestClient, VphoneGuestEndpoint, VphonePutFileOptions, VphoneRpcError};
use super::readiness::{
    VPHONE_TEMPLATE_ACTION, VphoneCloneSource, VphoneProbe, VphoneReadinessContext, choose_clone_source, evaluate_vphone_readiness, probe_vphone_host,
};
use super::snapshot::VphoneSnapshot;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BoxDetachSpec, BoxProcReleaseParams, BoxProcSignalParams, DeviceCapacity, DeviceHostBoxInfo, DeviceHostKind, DeviceHostReadiness, DeviceHostStatus,
    DeviceHostStreamInfo, DevicePlatform, DeviceReadinessCheck, DeviceReadinessState, DeviceScreen, DeviceStreamInfo, DeviceStreamKind, DeviceSummary,
    VPHONE_HOST_PREFIX, VPHONE_RESEARCH_LABEL, VPHONE_RESEARCH_NOTICE, box_methods, device_key,
};
use orq_boxes_1::boxes::contracts::{BoxConnectionExt, BoxExecOptions, BoxHostForward, BoxProcess, BoxProcessExt};
use orq_config_3::config_pkg::{DevicesVphoneHostSettings, StoredDeviceLease};
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric, is_device_error};
use orq_devices_1::devices::host::{
    DeviceActionOutcome, DeviceActionRequest, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceHost, DeviceHostProgress,
    DeviceHostProgressState, DeviceHostState, DeviceHostTool,
    DeviceInstalledApp, DeviceReleaseOptions, DeviceResearchInfo, DeviceRunOptions, DeviceUploadedFile, ProgressFn,
};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::crypto::random_uuid;
use rt::events::{Emitter, Subscription};
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions, WriteStreamOptions};
use rt::json::{self, Map, Value};
use rt::path::{SEP, basename, dirname, join};
use rt::process::SIGTERM;
use rt::stream::{Readable, pipeline};
use rt::time::{now_ms, set_timeout, timeout};
use rt::{Deferred, Error, Promise, num};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::{Rc, Weak};

pub use super::cli::VphoneBoxLink;

/// What [`VphoneDeviceHost::new`] takes.
#[derive(Clone)]
pub struct VphoneHostDeps {
    pub box_id: String,
    /// The machine's name ("Studio Mac").
    pub machine_name: String,
    /// The box link, when the machine has ever connected.
    pub link: Rc<dyn Fn() -> Option<Rc<VphoneBoxLink>>>,
    /// `box()`.
    pub box_info: Rc<dyn Fn() -> DeviceHostBoxInfo>,
    /// This machine's research settings (read per call).
    pub settings: Rc<dyn Fn() -> DevicesVphoneHostSettings>,
    /// Leases on this host that are active now.
    pub active_leases: Rc<dyn Fn() -> Vec<StoredDeviceLease>>,
    /// 0700 directory for this host's machine records (port + token).
    pub state_dir: String,
    /// 0700 directory builds are staged in before they go to a VM.
    pub uploads_dir: String,
    pub logger: Rc<dyn Logger>,
}

/// One running research iPhone.
struct VphoneMachineRecord {
    name: String,
    lease_id: RefCell<String>,
    /// The `--api-listen` port on the Mac.
    box_port: Cell<u16>,
    token: String,
    proc_id: String,
    os_version: RefCell<String>,
    screen: Cell<Option<DeviceScreen>>,
    forward: RefCell<Option<Rc<dyn BoxHostForward>>>,
    client: RefCell<Option<Rc<VphoneGuestClient>>>,
    process: RefCell<Option<Rc<dyn BoxProcess>>>,
    snapshot: RefCell<Option<Rc<VphoneSnapshot>>>,
}

const IPA_EXTENSIONS: &[&str] = &[".ipa", ".tipa"];
const GIB: i64 = 1024 * 1024 * 1024;

/// The host. Shared as `Rc<VphoneDeviceHost>`; it keeps a `Weak` to itself for the work it starts.
pub struct VphoneDeviceHost {
    this: Weak<Self>,
    id: String,
    label: String,
    deps: VphoneHostDeps,
    changed: Emitter<()>,
    bridge_token: String,
    bridge: Rc<VphoneBridge>,
    /// By machine name (`orq-<leaseId>`).
    machines: RefCell<IndexMap<String, Rc<VphoneMachineRecord>>>,
    checks: RefCell<Vec<DeviceReadinessCheck>>,
    checked_at: RefCell<Option<String>>,
    probe: RefCell<Option<Rc<VphoneProbe>>>,
    probing: RefCell<Option<Promise<rt::Result<DeviceHostReadiness>>>>,
    installing: Cell<bool>,
    disposed: Cell<bool>,
    unsubscribe_link: RefCell<Option<Subscription>>,
    watched_link: RefCell<Option<Rc<VphoneBoxLink>>>,
    reattaching: RefCell<Option<Promise<()>>>,
    /// Machines a boot of this process is making or giving up: a sweep leaves them alone.
    booting: RefCell<HashSet<String>>,
    sweeping: RefCell<Option<Promise<rt::Result<()>>>>,
    sweep_again: Cell<bool>,
}
impl VphoneMachineRecord {
    /// A machine without its screen, forward, client or process yet.
    fn new(name: String, lease_id: String, box_port: u16, token: String, proc_id: String, os_version: String) -> Rc<Self> {
        Rc::new(Self {
            name,
            lease_id: RefCell::new(lease_id),
            box_port: Cell::new(box_port),
            token,
            proc_id,
            os_version: RefCell::new(os_version),
            screen: Cell::default(),
            forward: RefCell::default(),
            client: RefCell::default(),
            process: RefCell::default(),
            snapshot: RefCell::default(),
        })
    }
    /// A machine only its name and process id are known of.
    fn unknown(name: String, proc_id: String) -> Rc<Self> {
        Self::new(name, String::new(), 0, String::new(), proc_id, String::new())
    }
    /// The client `method` is about to be called on.
    fn live_client(&self, method: &str) -> rt::Result<Rc<VphoneGuestClient>> {
        self.client.borrow().clone().ok_or_else(|| Error::type_error(format!("Cannot read properties of null (reading '{method}')")))
    }
    async fn close_forward(&self) {
        let forward = self.forward.borrow().clone();
        if let Some(forward) = forward {
            let _ = forward.close().await;
        }
    }
}

impl VphoneDeviceHost {
    /// Nothing runs before [`VphoneDeviceHost::start`].
    pub fn new(deps: VphoneHostDeps) -> Rc<Self> {
        let bridge_token = rt::buffer::to_hex(&rt::crypto::random_bytes(32));
        Rc::new_cyclic(|this: &Weak<Self>| {
            let owner = this.clone();
            let bridge = VphoneBridge::new(VphoneBridgeOptions {
                token: bridge_token.clone(),
                device: Rc::new(move |id| {
                    let machine = owner.upgrade()?.machines.borrow().get(id).cloned()?;
                    let client = machine.client.borrow().clone()?;
                    Some(VphoneBridgeDevice { client, screen: machine.screen.get().as_ref().map(VphoneScreenSize::from) })
                }),
                logger: deps.logger.clone(),
            });
            Self {
                this: this.clone(),
                id: vphone_host_id(&deps.box_id),
                label: format!("{VPHONE_RESEARCH_LABEL} on {}", deps.machine_name),
                deps,
                changed: Emitter::new(),
                bridge_token,
                bridge,
                machines: RefCell::default(),
                checks: RefCell::default(),
                checked_at: RefCell::default(),
                probe: RefCell::default(),
                probing: RefCell::default(),
                installing: Cell::new(false),
                disposed: Cell::new(false),
                unsubscribe_link: RefCell::default(),
                watched_link: RefCell::default(),
                reattaching: RefCell::default(),
                booting: RefCell::default(),
                sweeping: RefCell::default(),
                sweep_again: Cell::new(false),
            }
        })
    }

    /// Start the bridge and the first probe (the factory calls it once after adding the host).
    pub async fn start(&self) -> rt::Result<()> {
        if self.disposed.get() {
            return Ok(());
        }
        if let Err(error) = self.bridge.start().await {
            return if self.disposed.get() { Ok(()) } else { Err(error) };
        }
        self.emit();
        self.link_changed();
        Ok(())
    }

    /// The box record or its link changed: follow the connection, probe again when it comes back.
    pub fn link_changed(&self) {
        if self.disposed.get() {
            return;
        }
        let link = (self.deps.link)();
        let watched = self.watched_link.borrow().clone();
        if link.as_ref().map(Rc::as_ptr).map(<*const _>::cast::<()>) != watched.as_ref().map(Rc::as_ptr).map(<*const _>::cast::<()>) {
            if let Some(unsubscribe) = self.unsubscribe_link.take() {
                unsubscribe.off();
            }
            self.watched_link.replace(link.clone());
            let this = self.this.clone();
            let following = link.as_ref().map(|link| {
                link.on_status(Rc::new(move |connected| {
                    let Some(this) = this.upgrade() else { return };
                    this.emit();
                    if connected {
                        this.refresh(None).detach();
                    }
                }))
            });
            self.unsubscribe_link.replace(following);
        }
        self.emit();
        if link.is_some_and(|link| link.connected()) && self.probing.borrow().is_none() {
            self.refresh(None).detach();
        }
    }

    fn rc(&self) -> Rc<Self> {
        self.this.upgrade().expect("the host is shared as an Rc")
    }

    fn emit(&self) {
        if !self.disposed.get() {
            self.changed.emit(&());
        }
    }

    fn warn(&self, line: String, error: &str) {
        self.deps.logger.warn(&format!("{line} {error}"));
    }

    /// Probe now, whether or not the answer is awaited, or join the probe in flight.
    fn refresh(&self, signal: Option<AbortSignal>) -> Promise<rt::Result<DeviceHostReadiness>> {
        if let Some(probing) = &*self.probing.borrow() {
            return probing.clone();
        }
        let this = self.rc();
        let probing = rt::spawn(async move {
            let probed = this.probe_now(signal).await;
            this.probing.replace(None);
            probed
        });
        if !probing.is_settled() {
            self.probing.replace(Some(probing.clone()));
        }
        probing
    }

    async fn probe_now(&self, signal: Option<AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        let Some(link) = (self.deps.link)().filter(|link| link.connected()) else { return Ok(self.readiness()) };
        let probe = Rc::new(probe_vphone_host(link.clone(), signal.as_ref()).await);
        let settings = (self.deps.settings)();
        self.probe.replace(Some(probe.clone()));
        let sys = link.sys();
        let context = VphoneReadinessContext {
            sources_set: settings.iphone_source.is_some() && settings.cloudos_source.is_some(),
            can_elevate: sys.is_root || sys.can_elevate,
        };
        self.checks.replace(evaluate_vphone_readiness(&probe, context));
        self.checked_at.replace(Some(rt::date::now_iso()));
        self.emit();
        if let Some(cli) = &probe.cli {
            self.reattach().detach();
            let (this, sweep) = (self.rc(), self.sweep_released(link.clone(), VphoneCli::new(link, cli.clone())));
            rt::spawn(async move {
                if let Err(error) = sweep.await {
                    this.warn(format!("[devices] deleting released research iPhones on {} failed", this.deps.machine_name), error.message());
                }
            })
            .detach();
        }
        Ok(self.readiness())
    }

    /// `vm create orq-base --iphone-source … --cloudos-source …` with its stage banners as progress.
    async fn build_template(&self, signal: &AbortSignal, on_progress: &ProgressFn) -> rt::Result<()> {
        const STEP: &str = "template";
        let link = self.require_link()?;
        let cli = self.require_cli(&link)?;
        let settings = (self.deps.settings)();
        let set = |source: Option<String>| source.filter(|source| !source.is_empty());
        let (Some(iphone_source), Some(cloudos_source)) = (set(settings.iphone_source), set(settings.cloudos_source)) else {
            return Err(not_ready("Set both IPSW sources for this machine in Settings → Devices first."));
        };
        let args = cli.argv(&cli.create_template_args(VPHONE_BASE_MACHINE, &iphone_source, &cloudos_source)?);
        let (command, argv) = if link.sys().is_root {
            (args.command, args.args)
        } else {
            ("/usr/bin/sudo".to_owned(), [vec!["-n".to_owned(), args.command], args.args].concat())
        };
        let first_label = "Building the vphone template";
        self.installing.set(true);
        self.emit();
        on_progress(DeviceHostProgress { percent: Some(0.0), ..DeviceHostProgress::new(STEP, first_label, DeviceHostProgressState::Running) });
        let label = Rc::new(RefCell::new(first_label.to_owned()));
        let (stage, shown, progress) = (Cell::new(None::<usize>), label.clone(), on_progress.clone());
        let on_line: Rc<dyn Fn(&str)> = Rc::new(move |line| {
            let mut percent = None;
            if let Some(banner) = parse_stage_banner(line) {
                let index = create_stage_index(&banner);
                if index > stage.get() {
                    stage.set(index);
                }
                shown.replace(index.map_or(banner, |index| CREATE_STAGES[index].label.to_owned()));
                percent = Some(num::round(stage.get().unwrap_or(0) as f64 / CREATE_STAGES.len() as f64 * 100.0));
            }
            let step = DeviceHostProgress::new(STEP, shown.borrow().clone(), DeviceHostProgressState::Running);
            progress(DeviceHostProgress { percent, log_line: Some(line.to_owned()), ..step });
        });
        let options = RunOptions { signal: Some(signal.clone()), timeout_ms: Some(4 * 60 * 60_000), on_line: Some(on_line), ..Default::default() };
        let built = run_in_box(&*link, &command, &argv, options).await.and_then(|result| {
            if result.exit_code != 0 {
                let failed = DeviceHostProgress::new(STEP, label.borrow().clone(), DeviceHostProgressState::Failed);
                on_progress(DeviceHostProgress { detail: Some(last_line(&result)), ..failed });
                return Err(not_ready(format!("Building the vphone template failed: {}", last_line(&result))));
            }
            on_progress(DeviceHostProgress { percent: Some(100.0), ..DeviceHostProgress::new(STEP, "Template ready", DeviceHostProgressState::Done) });
            Ok(())
        });
        self.installing.set(false);
        self.emit();
        built
    }

    /// The steps of a boot. `may_exist`: its machine may exist, so a failure deletes it.
    async fn boot_machine(
        &self,
        link: &Rc<VphoneBoxLink>,
        cli: &VphoneCli,
        record: &Rc<VphoneMachineRecord>,
        may_exist: &Cell<bool>,
        signal: &AbortSignal,
        progress: impl Fn(&str, &str),
    ) -> rt::Result<DeviceBootResult> {
        let name = &record.name;
        progress("clone", "Cloning the research iPhone");
        let (lister, stop) = (cli.clone(), signal.clone());
        let templates = rt::spawn(async move { lister.list_templates(Some(&stop)).await });
        let (lister, stop) = (cli.clone(), signal.clone());
        let machines = rt::spawn(async move { lister.list_machines(Some(&stop)).await });
        // The first refusal ends the boot; it does not wait for the other list.
        let (templates, machines) = futures::try_join!(templates, machines)?;
        let Some(source) = choose_clone_source(&templates, &machines) else {
            return Err(not_ready(format!("{} has no vphone template to clone. Open Settings → Devices to set one up.", self.deps.machine_name)));
        };
        // Remembered first: a daemon that dies during the boot deletes the machine after its restart.
        self.save_record(record, true).await?;
        may_exist.set(true);
        let options = RunOptions { signal: Some(signal.clone()), ..Default::default() };
        let cloned = match source {
            VphoneCloneSource::Template { id, .. } => cli.create_from_template(name, &id, options),
            VphoneCloneSource::Machine { name: base } => cli.clone_machine(&base, name, options),
        };
        let cloned = cloned.await?;
        if cloned.exit_code != 0 {
            return Err(unavailable(format!("Cloning the research iPhone failed: {}", last_line(&cloned))));
        }
        throw_if_aborted(signal)?;

        progress("launch", "Starting the research iPhone");
        record.box_port.set(self.launch(link, cli, record, signal).await?);
        let forward = link.forward_to_host(record.box_port.get(), Default::default()).await?;
        let client = Rc::new(VphoneGuestClient::new(VphoneGuestEndpoint { port: forward.host_port(), token: record.token.clone() }));
        record.forward.replace(Some(forward));
        record.client.replace(Some(client.clone()));
        self.machines.borrow_mut().insert(name.clone(), record.clone());

        progress("boot", "Waiting for iOS to finish booting");
        self.wait_for_health(record, signal).await?;
        record.screen.set(read_screen(&client, Some(signal)).await);
        let info = cli.machine_info(name, Some(signal)).await.ok().flatten();
        let os_version = info.and_then(|info| info.ios_version).map_or_else(|| "iOS".to_owned(), |version| format!("iOS {version}"));
        record.os_version.replace(os_version);
        self.save_record(record, false).await?;
        self.emit();
        Ok(boot_result(record))
    }

    /// `vm launch` detached, its token in the environment; resolves the API port it printed.
    async fn launch(&self, link: &Rc<VphoneBoxLink>, cli: &VphoneCli, record: &Rc<VphoneMachineRecord>, signal: &AbortSignal) -> rt::Result<u16> {
        let VphoneArgv { command, args } = cli.argv(&cli.launch_args(&record.name));
        let process = link.exec(BoxExecOptions {
            command,
            args,
            env: Some(IndexMap::from([("VPHONE_API_TOKEN".to_owned(), record.token.clone())])),
            detach: Some(BoxDetachSpec { proc_id: record.proc_id.clone(), buffer_bytes: None }),
            ..Default::default()
        })?;
        record.process.replace(Some(process.clone()));
        let launched = Deferred::<rt::Result<u16>>::new();
        let recent = Rc::new(RefCell::new(VecDeque::<String>::new()));
        let (found, kept, token) = (launched.clone(), recent.clone(), record.token.clone());
        let on_line: Rc<dyn Fn(&str)> = Rc::new(move |raw| {
            // vphone-vm prints the token and the bearer header it expects: never keep those lines.
            let hidden = raw.contains(&token) || rt::re!(r"\btoken\b|authorization|bearer", "i").test(raw);
            let mut kept = kept.borrow_mut();
            kept.push_back(if hidden { "[api] (token line hidden)" } else { raw }.to_owned());
            if kept.len() > 20 {
                kept.pop_front();
            }
            if let Some(port) = parse_api_listen_port(raw) {
                found.resolve(Ok(port));
            }
        });
        let (split_out, split_err) = (Rc::new(line_splitter(on_line.clone())), Rc::new(line_splitter(on_line)));
        let out = split_out.clone();
        process.stdout().on_data(move |chunk| out.push(chunk));
        let err = split_err.clone();
        process.stderr().on_data(move |chunk| err.push(chunk));
        let failed = launched.clone();
        process.on_error(move |error| {
            failed.resolve(Err(error.clone()));
        });
        let ended = launched.clone();
        process.on_exit(move |code, _| {
            split_out.flush();
            split_err.flush();
            let code = code.map_or_else(|| "signal".to_owned(), |code| code.to_string());
            let recent = recent.borrow();
            let last = recent.iter().rfind(|line| !line.contains("token line hidden")).map_or("no output", String::as_str);
            ended.resolve(Err(Error::new(format!("vphone-cli vm launch exited ({code}): {last}"))));
        });
        let aborted = launched.clone();
        let abort = signal.on_abort(move |_| {
            aborted.resolve(Err(Error::new("cancelled")));
        });
        let late = launched.clone();
        let timer = set_timeout(5 * 60_000, move || {
            late.resolve(Err(Error::new("vphone-cli vm launch did not report its API address in time")));
        });
        let port = launched.promise().await;
        timer.clear();
        signal.off(abort);
        port
    }

    /// Poll `/v1/health` until vphoned answers (the guest boots after `vm launch` returns).
    async fn wait_for_health(&self, record: &VphoneMachineRecord, signal: &AbortSignal) -> rt::Result<()> {
        const INTERVAL_MS: i64 = 2_000;
        let deadline = now_ms() + 10 * 60_000;
        loop {
            throw_if_aborted(signal)?;
            if record.process.borrow().as_ref().is_some_and(|process| process.exit_code().is_some()) {
                return Err(Error::new("the VM stopped while it booted"));
            }
            let options = VphoneCallOptions { signal: Some(signal.clone()), timeout_ms: Some(10_000) };
            let answered = match record.live_client("health") {
                Ok(client) => client.health(options).await,
                Err(error) => Err(error),
            };
            let Err(error) = answered else { return Ok(()) };
            if now_ms() >= deadline {
                return Err(Error::new(format!("vphoned did not answer in time ({})", error.message())));
            }
            wait_ms(INTERVAL_MS, signal).await;
        }
    }

    async fn teardown(&self, link: &Rc<VphoneBoxLink>, cli: Option<&VphoneCli>, record: &VphoneMachineRecord, may_exist: bool) {
        let name = &record.name;
        if let Some(cli) = cli {
            let _ = cli.stop(name, RunOptions::default()).await;
        }
        let process = record.process.borrow().clone();
        match process.filter(|process| process.exit_code().is_none()) {
            Some(process) => {
                process.kill(Some(SIGTERM));
            }
            None => {
                let params = BoxProcSignalParams { proc_id: record.proc_id.clone(), signal: "SIGTERM".to_owned() };
                let _ = link.request(box_methods::ProcSignal, params, Default::default()).await;
            }
        }
        let _ = link.request(box_methods::ProcRelease, BoxProcReleaseParams { proc_id: record.proc_id.clone() }, Default::default()).await;
        record.close_forward().await;
        let mut gone = !may_exist;
        if let Some(cli) = cli.filter(|_| may_exist) {
            let failed = |error: Error| DeviceCommandResult { exit_code: -1, stdout: String::new(), stderr: error.message().to_owned() };
            let deleted = cli.delete(name, RunOptions::default()).await.unwrap_or_else(failed);
            // A failed delete of a machine that is not there (any more) is done too.
            gone = deleted.exit_code == 0 || matches!(cli.machine_info(name, None).await, Ok(None));
            if !gone {
                self.warn(format!("[devices] deleting research iPhone {name} failed; retrying on the next check"), &last_line(&deleted));
            }
        }
        if gone {
            self.forget(name).await;
        } else {
            self.mark_released(name, &record.proc_id, None).await;
        }
    }

    async fn forget(&self, name: &str) {
        self.machines.borrow_mut().shift_remove(name);
        let _ = fs::rm(&self.record_path(name), RmOptions { force: true, ..Default::default() }).await;
        self.emit();
    }

    /// Released, its clone not deleted yet: keep a tombstone (no token) for [`Self::sweep_released`].
    async fn mark_released(&self, name: &str, proc_id: &str, record: Option<&VphoneMachineRecord>) {
        if let Some(record) = record {
            record.close_forward().await;
        }
        self.machines.borrow_mut().shift_remove(name);
        if let Err(error) = self.write_record(name, &json!({ "name": name, "procId": proc_id, "released": true })).await {
            self.warn(format!("[devices] remembering released research iPhone {name} failed"), error.message());
        }
        self.emit();
    }

    /// Delete the clones of released leases that could not be deleted then (offline, not probed, a failed delete), and of boots
    /// an earlier daemon did not finish. One sweep at a time; a probe during a sweep runs one more after it.
    fn sweep_released(&self, link: Rc<VphoneBoxLink>, cli: VphoneCli) -> Promise<rt::Result<()>> {
        if let Some(sweeping) = &*self.sweeping.borrow() {
            self.sweep_again.set(true);
            return sweeping.clone();
        }
        let this = self.rc();
        let sweeping = rt::spawn(async move {
            let swept = loop {
                this.sweep_again.set(false);
                let swept = this.sweep_once(&link, &cli).await;
                if swept.is_err() || !this.sweep_again.get() || this.disposed.get() {
                    break swept;
                }
            };
            this.sweeping.replace(None);
            swept
        });
        if !sweeping.is_settled() {
            self.sweeping.replace(Some(sweeping.clone()));
        }
        sweeping
    }

    async fn sweep_once(&self, link: &Rc<VphoneBoxLink>, cli: &VphoneCli) -> rt::Result<()> {
        let files = fs::readdir(&self.deps.state_dir).await.unwrap_or_default();
        let leased: HashSet<Option<String>> = (self.deps.active_leases)().into_iter().map(|lease| lease.device_id).collect();
        for file in files {
            let Some(name) = file.strip_suffix(".json") else { continue };
            let in_use = self.machines.borrow().contains_key(name) || self.booting.borrow().contains(name) || leased.contains(&Some(name.to_owned()));
            if !is_ours(name) || in_use {
                continue;
            }
            let text = fs::read_file_to_string(&self.record_path(name)).await.unwrap_or_else(|_| "null".to_owned());
            let Ok(raw) = json::parse(&text) else {
                // Without the parser's message: TypeScript's quotes the file, which holds a token.
                self.deps.logger.warn(&format!("[devices] the record of research iPhone {name} is not JSON"));
                continue;
            };
            if !["released", "booting"].iter().any(|key| raw.get(key) == Some(&Value::Bool(true))) {
                continue;
            }
            let proc_id = raw.get("procId").and_then(Value::as_str).map_or_else(|| format!("vphone-{name}"), str::to_owned);
            self.teardown(link, Some(cli), &VphoneMachineRecord::unknown(name.to_owned(), proc_id), true).await;
        }
        Ok(())
    }

    fn live_record(&self, lease: &StoredDeviceLease) -> rt::Result<Rc<VphoneMachineRecord>> {
        let id = lease.device_id.as_deref().filter(|id| !id.is_empty());
        let record = id.and_then(|id| self.machines.borrow().get(id).cloned());
        record
            .filter(|record| record.client.borrow().is_some() && *record.lease_id.borrow() == lease.id)
            .ok_or_else(|| DeviceError::new(DeviceErrorCodeOrGeneric::DeviceLost, "This research iPhone is gone. Call open_device again.").into())
    }

    /// After a daemon restart: find each active lease's machine record and forward its API again. Each probe and each device list tries the
    /// ones still missing; one attempt at a time.
    fn reattach(&self) -> Promise<()> {
        if let Some(reattaching) = &*self.reattaching.borrow() {
            return reattaching.clone();
        }
        let this = self.rc();
        let reattaching = rt::spawn(async move {
            this.reattach_once().await;
            this.reattaching.replace(None);
        });
        if !reattaching.is_settled() {
            self.reattaching.replace(Some(reattaching.clone()));
        }
        reattaching
    }

    async fn reattach_once(&self) {
        let Some(link) = (self.deps.link)().filter(|link| link.connected()) else { return };
        for lease in (self.deps.active_leases)() {
            let Some(name) = lease.device_id.filter(|name| !name.is_empty() && !self.machines.borrow().contains_key(name) && is_ours(name)) else { continue };
            let Some(record) = self.load_record(&name).await else { continue };
            record.lease_id.replace(lease.id.clone());
            let attached: rt::Result<()> = async {
                let forward = link.forward_to_host(record.box_port.get(), Default::default()).await?;
                let client = Rc::new(VphoneGuestClient::new(VphoneGuestEndpoint { port: forward.host_port(), token: record.token.clone() }));
                record.forward.replace(Some(forward));
                record.client.replace(Some(client.clone()));
                client.health(VphoneCallOptions { signal: None, timeout_ms: Some(10_000) }).await?;
                record.screen.set(read_screen(&client, None).await);
                Ok(())
            }
            .await;
            if let Err(error) = attached {
                record.close_forward().await;
                self.warn(format!("[devices] research iPhone {name} did not answer after a restart"), error.message());
                continue;
            }
            if self.disposed.get() || !(self.deps.active_leases)().iter().any(|active| active.id == lease.id) {
                record.close_forward().await;
                continue;
            }
            if !lease.os_version.is_empty() {
                record.os_version.replace(lease.os_version);
            }
            self.machines.borrow_mut().insert(name, record);
            self.emit();
        }
    }

    fn record_path(&self, name: &str) -> String {
        join(&[&self.deps.state_dir, &format!("{name}.json")])
    }

    /// `booting`: its boot is not done, so a restarted daemon deletes the machine.
    async fn save_record(&self, record: &VphoneMachineRecord, booting: bool) -> rt::Result<()> {
        let mut saved = json!({
            "name": record.name,
            "leaseId": *record.lease_id.borrow(),
            "boxPort": record.box_port.get(),
            "token": record.token,
            "procId": record.proc_id,
            "osVersion": *record.os_version.borrow(),
        });
        if booting {
            saved["booting"] = Value::Bool(true);
        }
        self.write_record(&record.name, &saved).await
    }

    /// Written whole: a sweep or a restarted daemon may read it at any time.
    async fn write_record(&self, name: &str, record: &Value) -> rt::Result<()> {
        fs::mkdir(&self.deps.state_dir, MkdirOptions { recursive: true, mode: 0o700 }).await?;
        let path = self.record_path(name);
        let temp = format!("{path}.{}.tmp", random_uuid());
        fs::write_file_with(&temp, json::stringify(record), WriteFileOptions { mode: 0o600, ..Default::default() }).await?;
        fs::rename(&temp, &path).await
    }

    async fn load_record(&self, name: &str) -> Option<Rc<VphoneMachineRecord>> {
        let raw = json::parse(&fs::read_file_to_string(&self.record_path(name)).await.ok()?).ok()?;
        let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_owned);
        let box_port = raw.get("boxPort").and_then(json::num)? as u16;
        let (token, proc_id) = (text("token")?, text("procId")?);
        let os_version = text("osVersion").unwrap_or_else(|| "iOS".to_owned());
        Some(VphoneMachineRecord::new(name.to_owned(), text("leaseId").unwrap_or_default(), box_port, token, proc_id, os_version))
    }

    fn require_link(&self) -> rt::Result<Rc<VphoneBoxLink>> {
        (self.deps.link)().filter(|link| link.connected()).ok_or_else(|| not_ready(format!("{} is offline.", self.deps.machine_name)))
    }

    fn require_cli(&self, link: &Rc<VphoneBoxLink>) -> rt::Result<VphoneCli> {
        self.cli(link).ok_or_else(|| not_ready(format!("vphone-cli was not found on {}.", self.deps.machine_name)))
    }

    fn cli(&self, link: &Rc<VphoneBoxLink>) -> Option<VphoneCli> {
        Some(VphoneCli::new(link.clone(), self.probe.borrow().as_ref()?.cli.clone()?))
    }
}

/// The VM of a lease, as its actions reach it.
struct LeaseVm(Rc<VphoneMachineRecord>);
#[async_trait(?Send)]
impl VphoneActionTarget for LeaseVm {
    async fn call(&self, method: &str, params: Map<String, Value>, options: VphoneCallOptions) -> rt::Result<Map<String, Value>> {
        let error = match self.0.live_client("call")?.call(method, params, options).await {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };
        Err(match error.downcast_ref::<VphoneRpcError>() {
            Some(refused) if refused.code == "unreachable" => {
                DeviceError::new(DeviceErrorCodeOrGeneric::DeviceLost, "The research iPhone does not answer. Call open_device again.").into()
            }
            Some(refused) => unavailable(format!("The research iPhone refused {method}: {}", refused.message)),
            None => error,
        })
    }
    fn screen(&self) -> Option<VphoneScreenSize> {
        self.0.screen.get().as_ref().map(VphoneScreenSize::from)
    }
    fn snapshot(&self) -> Option<Rc<VphoneSnapshot>> {
        self.0.snapshot.borrow().clone()
    }
    fn set_snapshot(&self, snapshot: Rc<VphoneSnapshot>) {
        self.0.snapshot.replace(Some(snapshot));
    }
}

#[async_trait(?Send)]
impl DeviceHost for VphoneDeviceHost {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> DeviceHostKind {
        DeviceHostKind::Byo
    }
    fn label(&self) -> &str {
        &self.label
    }
    fn platforms(&self) -> &[DevicePlatform] {
        &[DevicePlatform::Ios]
    }
    fn state(&self) -> DeviceHostState {
        let state = |status, detail: String| DeviceHostState { status, detail: Some(detail) };
        if !(self.deps.link)().is_some_and(|link| link.connected()) {
            let offline = format!("{} is offline. Its research iPhones keep running.", self.deps.machine_name);
            return state(DeviceHostStatus::Unreachable, offline);
        }
        if self.installing.get() {
            return state(DeviceHostStatus::Installing, "Building the vphone template…".to_owned());
        }
        if self.checked_at.borrow().is_none() || self.bridge.origin().is_none() {
            return state(DeviceHostStatus::Starting, "Checking the Mac…".to_owned());
        }
        if let Some(failed) = self.checks.borrow().iter().find(|check| check.state != DeviceReadinessState::Ok) {
            return state(DeviceHostStatus::NeedsSetup, failure(failed));
        }
        DeviceHostState { status: DeviceHostStatus::Ready, detail: None }
    }
    fn readiness(&self) -> DeviceHostReadiness {
        let checks = self.checks.borrow().clone();
        let ready = !checks.is_empty() && checks.iter().all(|check| check.state == DeviceReadinessState::Ok);
        DeviceHostReadiness { ready, checks, checked_at: self.checked_at.borrow().clone() }
    }
    /// A probe in flight is shared (its first caller's `signal` ends it).
    async fn refresh_readiness(&self, signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        self.refresh(signal.cloned()).await
    }
    /// A clone takes 8 GB by default; it keeps room for macOS.
    fn capacity(&self) -> DeviceCapacity {
        let mem_bytes = (self.deps.link)().map_or(0, |link| link.sys().mem_bytes);
        let used = (self.deps.active_leases)().len() as i64;
        DeviceCapacity { used, total: (mem_bytes / (12 * GIB)).clamp(1, 4), basis: None }
    }
    fn box_info(&self) -> Option<DeviceHostBoxInfo> {
        Some((self.deps.box_info)())
    }
    fn research(&self) -> Option<DeviceResearchInfo> {
        Some(DeviceResearchInfo { notice: VPHONE_RESEARCH_NOTICE.to_owned() })
    }
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, actions: Option<&[String]>) -> rt::Result<()> {
        self.refresh(Some(signal.clone())).await?;
        let template = self.checks.borrow().iter().find(|check| check.id == "template").cloned();
        let fixable = template.is_some_and(|check| check.state != DeviceReadinessState::Ok && check.fix_action_id.as_deref() == Some(VPHONE_TEMPLATE_ACTION));
        if fixable && actions.is_none_or(|actions| actions.iter().any(|action| action == VPHONE_TEMPLATE_ACTION)) {
            self.build_template(signal, &on_progress).await?;
            self.refresh(Some(signal.clone())).await?;
        }
        let failed: Vec<String> = self.checks.borrow().iter().filter(|check| check.state != DeviceReadinessState::Ok).map(failure).collect();
        if !failed.is_empty() {
            return Err(not_ready(format!("{} is not ready for research iPhones. {}", self.deps.machine_name, failed.join(" "))));
        }
        Ok(())
    }
    fn hub_origin(&self) -> Option<String> {
        self.bridge.origin()
    }
    fn hub_token(&self) -> Option<String> {
        Some(self.bridge_token.clone())
    }
    fn stream_capabilities(&self) -> Option<DeviceHostStreamInfo> {
        // vphone-vm encodes in its own process with the Mac's hardware encoder.
        Some(DeviceHostStreamInfo { ios_h264: true })
    }
    fn agent_device_config_path(&self) -> Option<String> {
        None
    }
    /// Leases whose VM is not attached yet are tried first: a device missing here ends its lease.
    async fn list_devices(&self, _signal: Option<&AbortSignal>) -> rt::Result<Vec<DeviceSummary>> {
        self.reattach().await;
        let summary = |machine: &Rc<VphoneMachineRecord>| DeviceSummary {
            key: device_key(&self.id, &machine.name),
            host_id: self.id.clone(),
            id: machine.name.clone(),
            platform: DevicePlatform::Ios,
            name: "Research iPhone".to_owned(),
            os_version: machine.os_version.borrow().clone(),
            profile: None,
            booted: machine.client.borrow().is_some(),
            lease_id: Some(machine.lease_id.borrow().clone()),
        };
        Ok(self.machines.borrow().values().map(summary).collect())
    }
    async fn boot(&self, request: DeviceBootRequest, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        if let Some(device_id) = &request.device_id {
            let existing = self.machines.borrow().get(device_id).cloned();
            let Some(existing) = existing.filter(|existing| existing.client.borrow().is_some() && !request.fresh) else {
                let made = "Research iPhones are made for each lease: open a new one.";
                return Err(DeviceError::new(DeviceErrorCodeOrGeneric::DeviceNotFound, made).into());
            };
            existing.lease_id.replace(request.lease_id);
            return Ok(boot_result(&existing));
        }
        if !self.readiness().ready {
            let unready = || format!("{} is not ready for research iPhones.", self.deps.machine_name);
            return Err(not_ready(self.state().detail.unwrap_or_else(unready)));
        }
        let link = self.require_link()?;
        let cli = self.require_cli(&link)?;
        let name = machine_name_for_lease(&request.lease_id);
        let proc_id = format!("vphone-{name}");
        let record = VphoneMachineRecord::new(name, request.lease_id, 0, rt::crypto::random_hex(32), proc_id, "iOS".to_owned());
        let may_exist = Cell::new(false);
        let progress = |step: &str, label: &str| {
            if let Some(on_progress) = &on_progress {
                on_progress(DeviceHostProgress::new(step, label, DeviceHostProgressState::Running));
            }
        };
        self.booting.borrow_mut().insert(record.name.clone());
        let booted = self.boot_machine(&link, &cli, &record, &may_exist, signal, progress).await;
        if booted.is_err() {
            self.teardown(&link, Some(&cli), &record, may_exist.get()).await;
        }
        self.booting.borrow_mut().remove(&record.name);
        let error = match booted {
            Ok(booted) => return Ok(booted),
            Err(error) => error,
        };
        throw_if_aborted(signal)?;
        if is_device_error(&error) {
            return Err(error);
        }
        self.deps.logger.error(&format!("[devices] starting a research iPhone on {} failed {}", self.deps.machine_name, error.message()));
        Err(unavailable(format!("The research iPhone did not start: {}", error.message())))
    }
    async fn shutdown(&self, device_id: &str, _signal: Option<&AbortSignal>) -> rt::Result<()> {
        let Some(link) = (self.deps.link)().filter(|link| link.connected() && is_ours(device_id)) else { return Ok(()) };
        if let Some(cli) = self.cli(&link) {
            let _ = cli.stop(device_id, RunOptions::default()).await;
        }
        let record = self.machines.borrow().get(device_id).cloned();
        if let Some(record) = record {
            record.close_forward().await;
            record.forward.replace(None);
            record.client.replace(None);
            self.emit();
        }
        Ok(())
    }
    /// A lease's clone is always deleted (`shutdown` or not): research iPhones are made per lease. Its record stays (as a 0600 tombstone
    /// without the token) until `vm delete` worked or the machine is gone: released while the Mac is offline or before the first probe found
    /// vphone-cli, the clone is deleted on the next probe instead of being orphaned.
    async fn release(&self, lease: &StoredDeviceLease, _options: DeviceReleaseOptions) -> rt::Result<()> {
        let name = lease.device_id.clone().unwrap_or_else(|| machine_name_for_lease(&lease.id));
        if !is_ours(&name) {
            return Ok(());
        }
        let link = (self.deps.link)();
        let known = self.machines.borrow().get(&name).cloned();
        let record = match known {
            Some(record) => Some(record),
            None => self.load_record(&name).await,
        };
        let proc_id = record.as_ref().map_or_else(|| format!("vphone-{name}"), |record| record.proc_id.clone());
        let Some(link) = link.filter(|link| link.connected()) else {
            self.mark_released(&name, &proc_id, record.as_deref()).await;
            return Ok(());
        };
        let mut cli = self.cli(&link);
        if cli.is_none() {
            // Not probed yet (a release right after a restart): find vphone-cli first.
            let _ = self.refresh(None).await;
            cli = self.cli(&link);
        }
        let record = record.unwrap_or_else(|| VphoneMachineRecord::unknown(name, proc_id));
        self.teardown(&link, cli.as_ref(), &record, true).await;
        Ok(())
    }
    async fn run(&self, _command: DeviceHostTool, _args: &[String], _options: DeviceRunOptions) -> rt::Result<DeviceCommandResult> {
        Err(DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, "Research iPhones have no simctl or adb: use device_action.").into())
    }
    async fn upload_file(&self, stream: Readable, name: &str, _signal: Option<&AbortSignal>) -> rt::Result<DeviceUploadedFile> {
        let dir = join(&[&self.deps.uploads_dir, &random_uuid()]);
        fs::mkdir(&dir, MkdirOptions { recursive: true, mode: 0o700 }).await?;
        let file = rt::re!("[^A-Za-z0-9._-]", "g").replace(&basename(name), "_");
        let path = join(&[&dir, if file.is_empty() { "app.ipa" } else { &file }]);
        let written = fs::create_write_stream(&path, WriteStreamOptions { mode: Some(0o600), ..Default::default() });
        pipeline(&[&stream, &written]).await?;
        Ok(DeviceUploadedFile { path })
    }
    fn can_install_app(&self) -> bool {
        true
    }
    async fn install_app(&self, lease: &StoredDeviceLease, uploaded_path: &str, signal: &AbortSignal) -> rt::Result<DeviceInstalledApp> {
        let record = self.live_record(lease)?;
        let real = fs::realpath(uploaded_path).await.ok().filter(|real| !real.is_empty());
        let root = fs::realpath(&self.deps.uploads_dir).await.unwrap_or_else(|_| self.deps.uploads_dir.clone());
        let Some(real) = real.filter(|real| real.starts_with(&format!("{root}{SEP}"))) else {
            return Err(invalid("That build was not uploaded for this device."));
        };
        let installed: rt::Result<DeviceInstalledApp> = async {
            if !IPA_EXTENSIONS.iter().any(|extension| real.to_lowercase().ends_with(extension)) {
                return Err(invalid(
                    "Research iPhones install .ipa archives: export the app as an .ipa (a device build, not a simulator .app) and install that.",
                ));
            }
            let guest_path = format!("/private/var/tmp/orq-{}.ipa", random_uuid());
            let client = record.live_client("putFile")?;
            let build = fs::create_read_stream(&real, Default::default());
            let put = VphonePutFileOptions { signal: Some(signal.clone()), mode: Some("644".to_owned()), timeout_ms: None };
            client.put_file(&guest_path, build.into(), put).await?;
            // vphoned deletes the archive after installing it.
            let params = Map::from_iter([("path".to_owned(), Value::from(guest_path))]);
            let options = VphoneCallOptions { signal: Some(signal.clone()), timeout_ms: Some(15 * 60_000) };
            let result = LeaseVm(record).call("apps.install", params, options).await?;
            let text = |key: &str| result.get(key).and_then(Value::as_str).map(str::to_owned);
            let app_id = text("bundle_id");
            let summary = text("msg").unwrap_or_else(|| format!("Installed {}.", app_id.as_deref().unwrap_or("the app")));
            Ok(DeviceInstalledApp { app_id, summary })
        }
        .await;
        let _ = fs::rm(&dirname(&real), RmOptions { recursive: true, force: true, ..Default::default() }).await;
        installed
    }
    async fn perform_action(&self, lease: &StoredDeviceLease, action: &DeviceActionRequest, signal: &AbortSignal) -> rt::Result<Option<DeviceActionOutcome>> {
        let vm = LeaseVm(self.live_record(lease)?);
        perform_vphone_action(&vm, action, signal).await.map(Some)
    }
    async fn front_app(&self, lease: &StoredDeviceLease, signal: &AbortSignal) -> rt::Result<Option<String>> {
        let options = VphoneCallOptions { signal: Some(signal.clone()), timeout_ms: None };
        let front = LeaseVm(self.live_record(lease)?).call("apps.foreground", Map::new(), options).await?;
        Ok(Some(front.get("bundle_id").and_then(Value::as_str).unwrap_or_default().to_owned()))
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changed.on(move |()| listener())
    }
    async fn dispose(&self) -> rt::Result<()> {
        self.disposed.set(true);
        if let Some(unsubscribe) = self.unsubscribe_link.take() {
            unsubscribe.off();
        }
        self.bridge.close().await;
        let machines: Vec<_> = self.machines.borrow().values().cloned().collect();
        for record in machines {
            record.close_forward().await;
        }
        self.machines.borrow_mut().clear();
        self.changed.remove_all();
        Ok(())
    }
}

fn not_ready(message: impl Into<String>) -> Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::PlatformNotReady, message).into()
}
fn unavailable(message: impl Into<String>) -> Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, message).into()
}
fn invalid(message: impl Into<String>) -> Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::InvalidArgument, message).into()
}

/// "macOS 15 or newer: This Mac runs …".
fn failure(check: &DeviceReadinessCheck) -> String {
    format!("{}: {}", check.label, check.detail.as_deref().unwrap_or("missing"))
}

fn throw_if_aborted(signal: &AbortSignal) -> rt::Result<()> {
    if signal.aborted() {
        return Err(DeviceError::new(DeviceErrorCodeOrGeneric::Cancelled, "The research iPhone was released before it finished starting.").into());
    }
    Ok(())
}

/// Only machines this host made (`orq-<leaseId>`); never the base machine or the owner's own.
fn is_ours(name: &str) -> bool {
    rt::re!("^orq-[A-Za-z0-9-]+$").test(name) && name != VPHONE_BASE_MACHINE
}

fn boot_result(record: &VphoneMachineRecord) -> DeviceBootResult {
    DeviceBootResult {
        device_id: record.name.clone(),
        name: "Research iPhone".to_owned(),
        os_version: record.os_version.borrow().clone(),
        screen: record.screen.get(),
        stream: DeviceStreamInfo { kind: DeviceStreamKind::ServeSim, device_param: record.name.clone() },
    }
}

/// The screen in points from `device.screen` (tolerant of IcliKit's key names).
async fn read_screen(client: &VphoneGuestClient, signal: Option<&AbortSignal>) -> Option<DeviceScreen> {
    let options = VphoneCallOptions { signal: signal.cloned(), timeout_ms: Some(15_000) };
    parse_screen(&client.call("device.screen", Map::new(), options).await.ok()?)
}

fn parse_screen(result: &Map<String, Value>) -> Option<DeviceScreen> {
    let source = result.get("screen").and_then(Value::as_object).unwrap_or(result);
    let pick = |keys: &[&str]| {
        let positive = |key: &&str| source.get(*key).and_then(json::num).filter(|value| value.is_finite() && *value > 0.0);
        keys.iter().find_map(positive)
    };
    let scale = pick(&["scale", "native_scale", "nativeScale"]).unwrap_or(3.0);
    let width = pick(&["width", "points_width", "pointsWidth", "bounds_width"]);
    let height = pick(&["height", "points_height", "pointsHeight", "bounds_height"]);
    let (mut width, mut height) = match (width, height) {
        (Some(width), Some(height)) => (width, height),
        _ => {
            let (width, height) = (pick(&["pixel_width", "pixelWidth", "native_width"]), pick(&["pixel_height", "pixelHeight", "native_height"]));
            (width? / scale, height? / scale)
        }
    };
    // Pixels reported as points: a phone is never wider than ~1100 points.
    if width > 1100.0 && height > 1100.0 {
        width /= scale;
        height /= scale;
    }
    Some(DeviceScreen { width: num::round(width.min(height)), height: num::round(width.max(height)), scale })
}

/// `ms`, or until `signal` aborts from now on.
async fn wait_ms(ms: i64, signal: &AbortSignal) {
    let aborted = Deferred::new();
    let promise = aborted.promise();
    let abort = signal.on_abort(move |_| {
        aborted.resolve(());
    });
    timeout(ms, promise).await;
    signal.off(abort);
}

/// A vphone host's id: `vphone:<boxId>` (the box's own `box:<boxId>` host runs its simulators).
pub fn vphone_host_id(box_id: &str) -> String {
    format!("{VPHONE_HOST_PREFIX}{box_id}")
}

#[cfg(test)]
#[path = "host_test.rs"]
mod host_test;
