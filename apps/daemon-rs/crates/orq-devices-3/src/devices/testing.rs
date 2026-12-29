//! Port of apps/daemon/src/devices/testing.ts: test doubles for the device module: a scriptable host, a factory that adds it, an
//! action executor that records calls, and a service over a temp appdir. For tests only.
//!
//! What a TS test assigns (`host.status = …`, `host.bootImpl = …`) is a public cell here: `host.status.replace(…)`,
//! `*host.boot_impl.borrow_mut() = …`. A replaced implementation can be kept and called: `let original = host.boot_impl.borrow().clone()`.
use super::machine_access::DeviceMachineAccess;
use super::screenshots::DeviceScreenshots;
use super::service::{DeviceService, DeviceServiceDeps, DeviceServiceStopOptions};
use async_trait::async_trait;
use bytes::Bytes;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    DeviceActionInput, DeviceCapacity, DeviceCapacityBasis, DeviceHostBoxInfo, DeviceHostKind, DeviceHostPoolInfo, DeviceHostReadiness,
    DeviceHostStatus, DeviceHostStreamInfo, DevicePlatform, DeviceReadinessCheck, DeviceReadinessState, DeviceScreen, DeviceStreamInfo,
    DeviceStreamKind, DeviceSummary, DevicesEventType, DevicesSettings, MachineCapabilities, MachineCapability, MachineProblem, MachineVisibility,
};
use orq_boxes_service_2::machines::ports::MachineBoxPolicy;
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::host::{
    AgentDeviceCommand, DeviceActionOutcome, DeviceActionRequest, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceDirectStream, DeviceHost,
    DeviceHostCacheState, DeviceHostFactory, DeviceHostFactoryContext, DeviceHostFactoryStopOptions, DeviceHostProgress, DeviceHostProgressState,
    DeviceHostProvisionRequest, DeviceHostState, DeviceHostTool, DeviceInstalledApp, DeviceReleaseOptions, DeviceRentalQuote, DeviceResearchInfo,
    DeviceRunOptions, DeviceUploadedFile, ProgressFn,
};
use orq_devices_1::devices::store::{DeviceLeaseStore, DevicePoolStore, DevicePoolStoreOptions, DeviceSettingsStore, DeviceStoreOptions};
use orq_devices_2::devices::actions::{DeviceActionContext, DeviceActionExecutor, DeviceActionLogFields, DeviceActionResult, DeviceInstallResult, DeviceRestartedApp};
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::json::Value;
use rt::path::join;
use rt::stream::Readable;
use rt::zlib::{self, ZlibOptions};
use rt::{Deferred, LocalBoxFuture, Promise, fs};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// [`FakeDeviceHost::boot_impl`].
pub type FakeBootFn = Rc<dyn Fn(DeviceBootRequest, AbortSignal) -> LocalBoxFuture<'static, rt::Result<DeviceBootResult>>>;
/// [`FakeDeviceHost::ensure_impl`].
pub type FakeEnsureFn = Rc<dyn Fn(AbortSignal) -> LocalBoxFuture<'static, rt::Result<()>>>;
/// [`FakeDeviceHost::run_impl`].
pub type FakeRunFn = Rc<dyn Fn(DeviceHostTool, Vec<String>) -> LocalBoxFuture<'static, rt::Result<DeviceCommandResult>>>;
/// [`FakeDeviceHost::list_impl`].
pub type FakeListFn = Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<Vec<DeviceSummary>>>>;
/// [`FakeDeviceHost::destroy`].
pub type FakeDestroyFn = Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<()>>>;
/// [`FakeDeviceHost::perform_action`].
pub type FakePerformActionFn = Rc<dyn Fn(StoredDeviceLease, DeviceActionRequest, AbortSignal) -> LocalBoxFuture<'static, rt::Result<Option<DeviceActionOutcome>>>>;
/// [`FakeDeviceHost::install_app`]: `(lease, uploaded_path, signal)`.
pub type FakeInstallAppFn = Rc<dyn Fn(StoredDeviceLease, String, AbortSignal) -> LocalBoxFuture<'static, rt::Result<DeviceInstalledApp>>>;
/// [`FakeHostFactory::provision`].
pub type FakeProvisionFn = Rc<dyn Fn(DeviceHostProvisionRequest, AbortSignal) -> LocalBoxFuture<'static, rt::Result<Rc<dyn DeviceHost>>>>;

/// One `release` a [`FakeDeviceHost`] got.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeReleased {
    pub lease: StoredDeviceLease,
    pub shutdown: bool,
}
/// One `viewers_changed` a [`FakeDeviceHost`] got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeViewerCount {
    pub device_id: String,
    pub count: i64,
}
/// One `run` a [`FakeDeviceHost`] got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeRun {
    pub command: DeviceHostTool,
    pub args: Vec<String>,
}
/// One `upload_file` a [`FakeDeviceHost`] got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeUpload {
    pub name: String,
    pub bytes: usize,
}

/// A host whose state, capacity and boots the test sets.
pub struct FakeDeviceHost {
    events: Emitter<()>,
    id: String,
    kind: DeviceHostKind,
    platforms: Vec<DevicePlatform>,
    label: String,
    pub status: RefCell<DeviceHostState>,
    pub checks: RefCell<Vec<DeviceReadinessCheck>>,
    pub total: Cell<i64>,
    /// Set: what `total` was measured from.
    pub capacity_basis: RefCell<Option<DeviceCapacityBasis>>,
    /// Set: a research host with this notice.
    pub research_notice: RefCell<Option<String>>,
    /// Set: a box host (rented, or the owner's machine) on this box.
    pub box_info: RefCell<Option<DeviceHostBoxInfo>>,
    /// The environment problems it reports.
    pub problem_list: RefCell<Vec<MachineProblem>>,
    pub booted: RefCell<Vec<DeviceBootRequest>>,
    pub released: RefCell<Vec<FakeReleased>>,
    pub ensured: RefCell<Vec<Option<Vec<String>>>>,
    /// What `boot` does; default: a ready device named after the profile.
    pub boot_impl: RefCell<FakeBootFn>,
    /// What `ensure_ready` does; default: every check becomes ok.
    pub ensure_impl: RefCell<FakeEnsureFn>,
    /// Absent: it cannot be destroyed.
    pub destroy: RefCell<Option<FakeDestroyFn>>,
    /// What the host reports of its pool place (a box host near its deadline drains).
    pub pool: RefCell<Option<Rc<dyn Fn() -> Option<DeviceHostPoolInfo>>>>,
    /// What `agent_device_config_path` answers.
    pub agent_device_config: RefCell<Option<String>>,
    pub agent_device_command: RefCell<Option<Rc<dyn Fn() -> Option<AgentDeviceCommand>>>>,
    pub perform_action: RefCell<Option<FakePerformActionFn>>,
    /// What `front_app` answers.
    pub front_app: RefCell<Option<String>>,
    pub install_app: RefCell<Option<FakeInstallAppFn>>,
    pub cache_state: RefCell<Option<Rc<dyn Fn() -> Option<DeviceHostCacheState>>>>,
    /// Tests that extend the TS class or assign these methods set them here.
    pub direct_stream: RefCell<Option<Rc<dyn Fn() -> Option<DeviceDirectStream>>>>,
    pub stream_capabilities: RefCell<Option<Rc<dyn Fn() -> Option<DeviceHostStreamInfo>>>>,
    /// What `hub_origin` answers while ready, and `hub_token`.
    pub hub_origin_value: RefCell<String>,
    pub hub_token_value: RefCell<Option<String>>,
    /// `viewers_changed` calls.
    pub viewer_counts: RefCell<Vec<FakeViewerCount>>,
    /// What `run` does; default: refuses.
    pub run_impl: RefCell<FakeRunFn>,
    pub runs: RefCell<Vec<FakeRun>>,
    /// What `upload_file` read; it answers `/host/<name>`.
    pub uploads: RefCell<Vec<FakeUpload>>,
    /// Devices booted and not shut down (what `list_devices` answers), by id.
    pub running: RefCell<IndexMap<String, DeviceSummary>>,
    /// What `list_devices` does; default: the running devices.
    pub list_impl: RefCell<FakeListFn>,
}
impl FakeDeviceHost {
    /// `new FakeDeviceHost()`: `local`, an Android host labelled "This machine".
    pub fn local() -> Rc<Self> {
        Self::new("local", DeviceHostKind::Local, &[DevicePlatform::Android], "This machine")
    }

    /// `new FakeDeviceHost(id, kind, platforms, label)`: TS's default label is "This machine".
    pub fn new(id: &str, kind: DeviceHostKind, platforms: &[DevicePlatform], label: &str) -> Rc<Self> {
        Rc::new_cyclic(|this: &Weak<Self>| {
            let (booting, ensuring, listing) = (this.clone(), this.clone(), this.clone());
            Self {
                events: Emitter::new(),
                id: id.to_owned(),
                kind,
                platforms: platforms.to_vec(),
                label: label.to_owned(),
                status: RefCell::new(DeviceHostState { status: DeviceHostStatus::Ready, detail: None }),
                checks: RefCell::default(),
                total: Cell::new(2),
                capacity_basis: RefCell::default(),
                research_notice: RefCell::default(),
                box_info: RefCell::default(),
                problem_list: RefCell::default(),
                booted: RefCell::default(),
                released: RefCell::default(),
                ensured: RefCell::default(),
                boot_impl: RefCell::new(Rc::new(move |request, _signal| {
                    let result = booting.upgrade().map(|host| host.default_boot(&request)).ok_or_else(|| rt::Error::new("the fake host is gone"));
                    Box::pin(async move { result })
                })),
                ensure_impl: RefCell::new(Rc::new(move |_signal| {
                    if let Some(host) = ensuring.upgrade() {
                        host.checks.borrow_mut().iter_mut().for_each(|check| check.state = DeviceReadinessState::Ok);
                        host.status.replace(DeviceHostState { status: DeviceHostStatus::Ready, detail: None });
                    }
                    Box::pin(async { Ok(()) })
                })),
                destroy: RefCell::default(),
                pool: RefCell::default(),
                agent_device_config: RefCell::default(),
                agent_device_command: RefCell::default(),
                perform_action: RefCell::default(),
                front_app: RefCell::default(),
                install_app: RefCell::default(),
                cache_state: RefCell::default(),
                direct_stream: RefCell::default(),
                stream_capabilities: RefCell::default(),
                hub_origin_value: RefCell::new("http://127.0.0.1:9".to_owned()),
                hub_token_value: RefCell::default(),
                viewer_counts: RefCell::default(),
                run_impl: RefCell::new(Rc::new(|_command, _args| Box::pin(async { Err(rt::Error::new("not scripted")) }))),
                runs: RefCell::default(),
                uploads: RefCell::default(),
                running: RefCell::default(),
                list_impl: RefCell::new(Rc::new(move || {
                    let devices = listing.upgrade().map(|host| host.running.borrow().values().cloned().collect()).unwrap_or_default();
                    Box::pin(async move { Ok(devices) })
                })),
            }
        })
    }

    fn default_boot(&self, request: &DeviceBootRequest) -> DeviceBootResult {
        let device_id = format!("dev-{}", self.booted.borrow().len());
        let kind = if self.platforms.contains(&DevicePlatform::Ios) { DeviceStreamKind::ServeSim } else { DeviceStreamKind::ServeEmu };
        DeviceBootResult {
            device_id: device_id.clone(),
            name: request.profile.label.clone(),
            os_version: request.profile.os.clone(),
            screen: Some(DeviceScreen { width: 400.0, height: 800.0, scale: 2.0 }),
            stream: DeviceStreamInfo { kind, device_param: device_id },
        }
    }

    /// Tell the service something changed.
    pub fn changed(&self) {
        self.events.emit(&());
    }
}
#[async_trait(?Send)]
impl DeviceHost for FakeDeviceHost {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> DeviceHostKind {
        self.kind
    }
    fn label(&self) -> &str {
        &self.label
    }
    fn platforms(&self) -> &[DevicePlatform] {
        &self.platforms
    }
    fn state(&self) -> DeviceHostState {
        self.status.borrow().clone()
    }
    fn readiness(&self) -> DeviceHostReadiness {
        let checks = self.checks.borrow().clone();
        DeviceHostReadiness { ready: checks.iter().all(|check| check.state == DeviceReadinessState::Ok), checks, checked_at: None }
    }
    async fn refresh_readiness(&self, _signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        Ok(self.readiness())
    }
    fn capacity(&self) -> DeviceCapacity {
        DeviceCapacity { used: 0, total: self.total.get(), basis: self.capacity_basis.borrow().clone() }
    }
    fn box_info(&self) -> Option<DeviceHostBoxInfo> {
        self.box_info.borrow().clone()
    }
    fn pool(&self) -> Option<DeviceHostPoolInfo> {
        let pool = self.pool.borrow().clone();
        pool.and_then(|pool| pool())
    }
    fn cache_state(&self) -> Option<DeviceHostCacheState> {
        let state = self.cache_state.borrow().clone();
        state.and_then(|state| state())
    }
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, actions: Option<&[String]>) -> rt::Result<()> {
        self.ensured.borrow_mut().push(actions.map(<[String]>::to_vec));
        let checks = self.checks.borrow().clone();
        for check in checks {
            on_progress(DeviceHostProgress::new(check.id, check.label, DeviceHostProgressState::Running));
        }
        let ensure = self.ensure_impl.borrow().clone();
        ensure(signal.clone()).await?;
        self.changed();
        Ok(())
    }
    fn hub_origin(&self) -> Option<String> {
        (self.status.borrow().status == DeviceHostStatus::Ready).then(|| self.hub_origin_value.borrow().clone())
    }
    fn hub_token(&self) -> Option<String> {
        self.hub_token_value.borrow().clone()
    }
    fn direct_stream(&self) -> Option<DeviceDirectStream> {
        let direct = self.direct_stream.borrow().clone();
        direct.and_then(|direct| direct())
    }
    fn stream_capabilities(&self) -> Option<DeviceHostStreamInfo> {
        let capabilities = self.stream_capabilities.borrow().clone();
        capabilities.and_then(|capabilities| capabilities())
    }
    fn agent_device_config_path(&self) -> Option<String> {
        self.agent_device_config.borrow().clone()
    }
    fn agent_device_command(&self) -> Option<AgentDeviceCommand> {
        let command = self.agent_device_command.borrow().clone();
        command.and_then(|command| command())
    }
    fn viewers_changed(&self, device_id: &str, count: i64) {
        self.viewer_counts.borrow_mut().push(FakeViewerCount { device_id: device_id.to_owned(), count });
    }
    async fn perform_action(&self, lease: &StoredDeviceLease, action: &DeviceActionRequest, signal: &AbortSignal) -> rt::Result<Option<DeviceActionOutcome>> {
        let perform = self.perform_action.borrow().clone();
        match perform {
            Some(perform) => perform(lease.clone(), action.clone(), signal.clone()).await,
            None => Ok(None),
        }
    }
    async fn front_app(&self, _lease: &StoredDeviceLease, _signal: &AbortSignal) -> rt::Result<Option<String>> {
        Ok(self.front_app.borrow().clone())
    }
    fn can_install_app(&self) -> bool {
        self.install_app.borrow().is_some()
    }
    async fn install_app(&self, lease: &StoredDeviceLease, uploaded_path: &str, signal: &AbortSignal) -> rt::Result<DeviceInstalledApp> {
        let install = self.install_app.borrow().clone();
        match install {
            Some(install) => install(lease.clone(), uploaded_path.to_owned(), signal.clone()).await,
            None => Err(rt::Error::type_error("host.installApp is not a function")),
        }
    }
    fn research(&self) -> Option<DeviceResearchInfo> {
        self.research_notice.borrow().clone().map(|notice| DeviceResearchInfo { notice })
    }
    fn problems(&self) -> Vec<MachineProblem> {
        self.problem_list.borrow().clone()
    }
    async fn list_devices(&self, _signal: Option<&AbortSignal>) -> rt::Result<Vec<DeviceSummary>> {
        let list = self.list_impl.borrow().clone();
        list().await
    }
    async fn boot(&self, request: DeviceBootRequest, signal: &AbortSignal, _on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        self.booted.borrow_mut().push(request.clone());
        let boot = self.boot_impl.borrow().clone();
        let result = boot(request.clone(), signal.clone()).await?;
        let device = DeviceSummary {
            key: format!("{}/{}", self.id, result.device_id),
            host_id: self.id.clone(),
            id: result.device_id.clone(),
            platform: request.profile.platform,
            name: result.name.clone(),
            os_version: result.os_version.clone(),
            profile: Some(request.profile.id),
            booted: true,
            lease_id: Some(request.lease_id),
        };
        self.running.borrow_mut().insert(result.device_id.clone(), device);
        Ok(result)
    }
    async fn shutdown(&self, device_id: &str, _signal: Option<&AbortSignal>) -> rt::Result<()> {
        self.running.borrow_mut().shift_remove(device_id);
        Ok(())
    }
    async fn release(&self, lease: &StoredDeviceLease, options: DeviceReleaseOptions) -> rt::Result<()> {
        self.released.borrow_mut().push(FakeReleased { lease: lease.clone(), shutdown: options.shutdown });
        if let (true, Some(device_id)) = (options.shutdown, &lease.device_id) {
            self.running.borrow_mut().shift_remove(device_id);
        }
        Ok(())
    }
    async fn run(&self, command: DeviceHostTool, args: &[String], _options: DeviceRunOptions) -> rt::Result<DeviceCommandResult> {
        self.runs.borrow_mut().push(FakeRun { command, args: args.to_vec() });
        let run = self.run_impl.borrow().clone();
        run(command, args.to_vec()).await
    }
    async fn upload_file(&self, stream: Readable, name: &str, _signal: Option<&AbortSignal>) -> rt::Result<DeviceUploadedFile> {
        let bytes = stream.collect_bytes().await?.len();
        self.uploads.borrow_mut().push(FakeUpload { name: name.to_owned(), bytes });
        Ok(DeviceUploadedFile { path: format!("/host/{name}") })
    }
    fn can_destroy(&self) -> bool {
        self.destroy.borrow().is_some()
    }
    async fn destroy(&self) -> rt::Result<()> {
        let destroy = self.destroy.borrow().clone();
        match destroy {
            Some(destroy) => destroy().await,
            None => Err(rt::Error::type_error("host.destroy is not a function")),
        }
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |()| listener())
    }
    async fn dispose(&self) -> rt::Result<()> {
        Ok(())
    }
}

/// One `provision` a [`FakeHostFactory`] with rentable hosts got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FakeProvisioned {
    pub platform: DevicePlatform,
    pub approved: bool,
}

/// A factory that adds `hosts` at start (and can rent `rentable` ones on demand).
pub struct FakeHostFactory {
    kind: DeviceHostKind,
    platforms: Vec<DevicePlatform>,
    pub hosts: RefCell<Vec<Rc<dyn DeviceHost>>>,
    pub ctx: RefCell<Option<Rc<dyn DeviceHostFactoryContext>>>,
    pub provisioned: RefCell<Vec<FakeProvisioned>>,
    pub quote: RefCell<Option<DeviceRentalQuote>>,
    /// Absent: this kind never grows on demand.
    pub provision: RefCell<Option<FakeProvisionFn>>,
}
impl FakeHostFactory {
    /// `new FakeHostFactory(kind, platforms, hosts)`.
    pub fn new(kind: DeviceHostKind, platforms: &[DevicePlatform], hosts: Vec<Rc<dyn DeviceHost>>) -> Rc<Self> {
        Rc::new(Self {
            kind,
            platforms: platforms.to_vec(),
            hosts: RefCell::new(hosts),
            ctx: RefCell::default(),
            provisioned: RefCell::default(),
            quote: RefCell::default(),
            provision: RefCell::default(),
        })
    }

    /// `new FakeHostFactory(kind, platforms, hosts, rentable)`.
    pub fn with_rentable(kind: DeviceHostKind, platforms: &[DevicePlatform], hosts: Vec<Rc<dyn DeviceHost>>, rentable: impl Fn() -> Rc<dyn DeviceHost> + 'static) -> Rc<Self> {
        let factory = Self::new(kind, platforms, hosts);
        let this = Rc::downgrade(&factory);
        let provision: FakeProvisionFn = Rc::new(move |request, _signal| {
            let host = this.upgrade().map(|factory| {
                factory.provisioned.borrow_mut().push(FakeProvisioned { platform: request.platform, approved: request.approved });
                let host = rentable();
                let ctx = factory.ctx.borrow().clone();
                if let Some(ctx) = ctx {
                    ctx.add_host(host.clone());
                }
                host
            });
            Box::pin(async move { host.ok_or_else(|| rt::Error::new("the fake factory is gone")) })
        });
        factory.provision.replace(Some(provision));
        factory
    }
}
#[async_trait(?Send)]
impl DeviceHostFactory for FakeHostFactory {
    fn kind(&self) -> DeviceHostKind {
        self.kind
    }
    fn platforms(&self) -> &[DevicePlatform] {
        &self.platforms
    }
    async fn start(&self, ctx: Rc<dyn DeviceHostFactoryContext>) -> rt::Result<()> {
        self.ctx.replace(Some(ctx.clone()));
        for host in self.hosts.borrow().clone() {
            ctx.add_host(host.clone());
        }
        Ok(())
    }
    fn can_provision(&self) -> bool {
        self.provision.borrow().is_some()
    }
    async fn provision(&self, request: DeviceHostProvisionRequest, signal: &AbortSignal) -> rt::Result<Rc<dyn DeviceHost>> {
        let provision = self.provision.borrow().clone();
        match provision {
            Some(provision) => provision(request, signal.clone()).await,
            None => Err(rt::Error::type_error("factory.provision is not a function")),
        }
    }
    fn provision_quote(&self, _platform: DevicePlatform) -> Option<DeviceRentalQuote> {
        self.quote.borrow().clone()
    }
    fn settings_changed(&self, _settings: &DevicesSettings) {}
    async fn stop(&self, _options: DeviceHostFactoryStopOptions) -> rt::Result<()> {
        let ctx = self.ctx.borrow().clone();
        if let Some(ctx) = ctx {
            for host in self.hosts.borrow().clone() {
                ctx.remove_host(host.id());
            }
        }
        Ok(())
    }
}

/// What [`FakeMachineAccess::set`] sets; `None` fields take the fake's defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeMachinePolicy {
    /// Default: `box:<boxId>`.
    pub machine_id: Option<String>,
    pub visibility: MachineVisibility,
    /// Default: every capability on.
    pub capabilities: Option<MachineCapabilities>,
}

/// The machines registry as devices read it: set a paired box's policy, then `changed()`. Boxes without one are rentals.
#[derive(Default)]
pub struct FakeMachineAccess {
    pub policies: RefCell<IndexMap<String, MachineBoxPolicy>>,
    events: Emitter<()>,
}
impl FakeMachineAccess {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }
    /// Set a box's policy.
    pub fn set(&self, box_id: &str, policy: FakeMachinePolicy) {
        let policy = MachineBoxPolicy {
            machine_id: policy.machine_id.unwrap_or_else(|| format!("box:{box_id}")),
            visibility: policy.visibility,
            capabilities: policy.capabilities.unwrap_or(MachineCapabilities { devices: true, commands: true, chats: true }),
        };
        self.policies.borrow_mut().insert(box_id.to_owned(), policy);
    }
    /// Tell the listeners a policy changed.
    pub fn changed(&self) {
        self.events.emit(&());
    }
}
impl DeviceMachineAccess for FakeMachineAccess {
    fn policy_of_box(&self, box_id: &str) -> Option<MachineBoxPolicy> {
        self.policies.borrow().get(box_id).cloned()
    }
    fn allows_box(&self, box_id: &str, capability: MachineCapability) -> bool {
        self.policies.borrow().get(box_id).is_none_or(|policy| policy.visibility != MachineVisibility::Hidden && policy.capabilities.get(capability))
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |()| listener())
    }
}

/// One `execute` a [`FakeActionExecutor`] got.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeActionCall {
    /// The lease's id.
    pub lease: String,
    pub input: DeviceActionInput,
}

/// An executor that answers every action with a summary and records the calls.
pub struct FakeActionExecutor {
    pub calls: RefCell<Vec<FakeActionCall>>,
    pub installs: RefCell<Vec<String>>,
    pub launches: RefCell<Vec<String>>,
    /// What `execute` answers (an error: it throws).
    pub result: RefCell<Rc<dyn Fn(&DeviceActionInput) -> rt::Result<DeviceActionResult>>>,
    /// `restart_app` calls (lease ids), and what it answers.
    pub restarts: RefCell<Vec<String>>,
    pub restart_impl: RefCell<Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<DeviceRestartedApp>>>>,
}
impl FakeActionExecutor {
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            calls: RefCell::default(),
            installs: RefCell::default(),
            launches: RefCell::default(),
            result: RefCell::new(Rc::new(|input| {
                Ok(DeviceActionResult {
                    log: DeviceActionLogFields { summary: format!("did {}", input.action), ..Default::default() },
                    text: Some(format!("{} ok", input.action)),
                    ..Default::default()
                })
            })),
            restarts: RefCell::default(),
            restart_impl: RefCell::new(Rc::new(|| Box::pin(async { Ok(DeviceRestartedApp { app_id: "com.example.app".into() }) }))),
        })
    }
}
#[async_trait(?Send)]
impl DeviceActionExecutor for FakeActionExecutor {
    async fn execute(&self, ctx: &DeviceActionContext, input: &DeviceActionInput, _signal: &AbortSignal) -> rt::Result<DeviceActionResult> {
        self.calls.borrow_mut().push(FakeActionCall { lease: ctx.lease.id.clone(), input: input.clone() });
        let result = self.result.borrow().clone();
        result(input)
    }
    async fn install(&self, _ctx: &DeviceActionContext, local_path: &str, _signal: &AbortSignal) -> rt::Result<DeviceInstallResult> {
        self.installs.borrow_mut().push(local_path.to_owned());
        Ok(DeviceInstallResult { app_id: Some("com.example.app".into()), summary: "Installed com.example.app".into() })
    }
    async fn launch(&self, _ctx: &DeviceActionContext, app: &str, _signal: &AbortSignal) -> rt::Result<()> {
        self.launches.borrow_mut().push(app.to_owned());
        Ok(())
    }
    fn can_restart_app(&self) -> bool {
        true
    }
    async fn restart_app(&self, ctx: &DeviceActionContext, _signal: &AbortSignal) -> rt::Result<DeviceRestartedApp> {
        self.restarts.borrow_mut().push(ctx.lease.id.clone());
        let restart = self.restart_impl.borrow().clone();
        restart().await
    }
}

/// One event a test service published.
#[derive(Clone, Debug, PartialEq)]
pub struct TestDeviceEvent {
    pub r#type: DevicesEventType,
    pub payload: Value,
}

/// What [`start_test_device_service`] starts.
pub struct TestDeviceService {
    pub service: Rc<DeviceService>,
    pub dir: String,
    /// Every event published so far.
    pub events: Rc<RefCell<Vec<TestDeviceEvent>>>,
    pub actions: Rc<FakeActionExecutor>,
    bus: Emitter<TestDeviceEvent>,
}
impl TestDeviceService {
    /// Resolves with the payload of the first event (from this call on, awaited or not) `matches` accepts.
    pub fn next_event(&self, matches: impl Fn(DevicesEventType, &Value) -> bool + 'static) -> Promise<Value> {
        let found = Deferred::new();
        let promise = found.promise();
        let subscription: Rc<RefCell<Option<Subscription>>> = Rc::default();
        let own = subscription.clone();
        let listening = self.bus.on(move |event| {
            if !matches(event.r#type, &event.payload) {
                return;
            }
            if let Some(subscription) = own.take() {
                subscription.off();
            }
            found.resolve(event.payload.clone());
        });
        subscription.replace(Some(listening));
        promise
    }

    /// Stop the service and remove its appdir.
    pub async fn cleanup(&self) -> rt::Result<()> {
        self.service.stop(DeviceServiceStopOptions::default()).await?;
        fs::rm(&self.dir, fs::RmOptions::RECURSIVE_FORCE).await
    }
}

/// The argument of [`start_test_device_service`].
#[derive(Default)]
pub struct TestDeviceServiceOptions {
    pub factories: Vec<Rc<dyn DeviceHostFactory>>,
    /// Written to `devices.json` first, as its `settings`.
    pub settings: Option<Value>,
    /// Changes the deps before the service is built (TS spreads `options.deps` over them).
    pub deps: Option<Box<dyn FnOnce(&mut DeviceServiceDeps)>>,
}
impl TestDeviceServiceOptions {
    /// `{ factories }`.
    pub fn new(factories: Vec<Rc<dyn DeviceHostFactory>>) -> Self {
        Self { factories, settings: None, deps: None }
    }
    /// `{ settings }` too.
    pub fn settings(self, settings: Value) -> Self {
        Self { settings: Some(settings), ..self }
    }
    /// `{ deps }` too.
    pub fn deps(self, deps: impl FnOnce(&mut DeviceServiceDeps) + 'static) -> Self {
        Self { deps: Some(Box::new(deps)), ..self }
    }
}

/// A started service over a temp appdir; `settings` is written to devices.json first.
pub async fn start_test_device_service(options: TestDeviceServiceOptions) -> rt::Result<TestDeviceService> {
    let dir = fs::mkdtemp(&join(&[&rt::os::tmpdir(), "orq-devices-"])).await?;
    let file = |name: &str| join(&[&dir, name]);
    if let Some(settings) = options.settings {
        let text = rt::json::stringify(&serde_json::json!({ "version": 1, "settings": settings }));
        fs::write_file(&file("devices.json"), text).await?;
    }
    let events: Rc<RefCell<Vec<TestDeviceEvent>>> = Rc::default();
    let bus: Emitter<TestDeviceEvent> = Emitter::new();
    let actions = FakeActionExecutor::new();
    let quiet = rt::console::silent();
    let store = |name: &str| DeviceStoreOptions { file: file(name), logger: Some(quiet.clone()) };
    let (published, publisher) = (events.clone(), bus.clone());
    let mut deps = DeviceServiceDeps::new(
        DeviceSettingsStore::new(store("devices.json")),
        DeviceLeaseStore::new(store("device-leases.json")),
        options.factories,
        actions.clone(),
        DeviceScreenshots::new(file("screenshots"), Some(quiet.clone())),
        Rc::new(move |r#type, payload| {
            let event = TestDeviceEvent { r#type, payload };
            published.borrow_mut().push(event.clone());
            publisher.emit(&event);
        }),
    );
    deps.pool_store = Some(DevicePoolStore::new(DevicePoolStoreOptions { file: Some(file("device-pool.json")), logger: Some(quiet.clone()) }));
    deps.logger = Some(quiet.clone());
    deps.idle_timer = Some(false);
    if let Some(change) = options.deps {
        change(&mut deps);
    }
    let service = DeviceService::new(deps);
    service.start().await?;
    Ok(TestDeviceService { service, dir, events, actions, bus })
}

/// A solid RGBA PNG (filter 0 rows) in TS's default color.
pub fn solid_png(width: u32, height: u32) -> Bytes {
    solid_png_rgba(width, height, [200, 40, 40, 255])
}

/// `solidPng(width, height, rgba)`.
pub fn solid_png_rgba(width: u32, height: u32, rgba: [u8; 4]) -> Bytes {
    let mut row = vec![0];
    row.extend(rgba.repeat(width as usize));
    raw_png(width, height, 6, row.repeat(height as usize))
}

/// `raw` (each row behind its filter byte) as an 8-bit PNG: color type 2 is RGB, 6 is RGBA.
pub fn raw_png(width: u32, height: u32, color_type: u8, raw: Vec<u8>) -> Bytes {
    let mut ihdr = Vec::from(width.to_be_bytes());
    ihdr.extend(height.to_be_bytes());
    ihdr.extend([8, color_type, 0, 0, 0]);
    let idat = zlib::deflate_sync(raw, ZlibOptions::default()).expect("the default options deflate");
    let mut png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    for (kind, body) in [(b"IHDR", &ihdr[..]), (b"IDAT", &idat[..]), (b"IEND", &[][..])] {
        png.extend((body.len() as u32).to_be_bytes());
        let start = png.len();
        png.extend(kind);
        png.extend(body);
        let crc = zlib::crc32(&png[start..]);
        png.extend(crc.to_be_bytes());
    }
    png.into()
}
