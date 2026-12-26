//! Port of apps/daemon/src/devices/hosts/placeholder.ts: a host that exists but cannot run anything yet. Its readiness lists what it
//! lacks and every operation refuses. The stand-in factories add one until the real host lands, so the service, routes, tools and UI
//! already see the host and its checklist.
use async_trait::async_trait;
use orq_api_5::api_pkg::{DeviceCapacity, DeviceHostKind, DeviceHostReadiness, DeviceHostStatus, DevicePlatform, DeviceReadinessCheck, DeviceSummary};
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use orq_devices_1::devices::host::{
    DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceHost, DeviceHostState, DeviceHostTool, DeviceReleaseOptions, DeviceRunOptions,
    DeviceUploadedFile, ProgressFn,
};
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::stream::Readable;
use std::rc::Rc;

pub struct PlaceholderDeviceHost {
    id: String,
    kind: DeviceHostKind,
    label: String,
    platforms: Vec<DevicePlatform>,
    checks: Vec<DeviceReadinessCheck>,
    reason: String,
    /// `change`.
    events: Emitter<()>,
}
impl PlaceholderDeviceHost {
    /// `reason`: what every operation refuses with.
    pub fn new(
        id: impl Into<String>,
        kind: DeviceHostKind,
        label: impl Into<String>,
        platforms: &[DevicePlatform],
        checks: &[DeviceReadinessCheck],
        reason: impl Into<String>,
    ) -> Self {
        Self { id: id.into(), kind, label: label.into(), platforms: platforms.to_vec(), checks: checks.to_vec(), reason: reason.into(), events: Emitter::default() }
    }

    fn refusal<T>(&self) -> rt::Result<T> {
        Err(DeviceError::new(DeviceErrorCodeOrGeneric::PlatformNotReady, self.reason.clone()).into())
    }
}
#[async_trait(?Send)]
impl DeviceHost for PlaceholderDeviceHost {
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
        DeviceHostState { status: DeviceHostStatus::NeedsSetup, detail: Some(self.reason.clone()) }
    }
    fn readiness(&self) -> DeviceHostReadiness {
        DeviceHostReadiness { ready: false, checks: self.checks.clone(), checked_at: None }
    }
    async fn refresh_readiness(&self, _signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        Ok(self.readiness())
    }
    fn capacity(&self) -> DeviceCapacity {
        DeviceCapacity { used: 0, total: 0, basis: None }
    }
    async fn ensure_ready(&self, _signal: &AbortSignal, _on_progress: ProgressFn, _actions: Option<&[String]>) -> rt::Result<()> {
        self.refusal()
    }
    fn hub_origin(&self) -> Option<String> {
        None
    }
    fn agent_device_config_path(&self) -> Option<String> {
        None
    }
    async fn list_devices(&self, _signal: Option<&AbortSignal>) -> rt::Result<Vec<DeviceSummary>> {
        Ok(Vec::new())
    }
    async fn boot(&self, _request: DeviceBootRequest, _signal: &AbortSignal, _on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        self.refusal()
    }
    async fn shutdown(&self, _device_id: &str, _signal: Option<&AbortSignal>) -> rt::Result<()> {
        Ok(())
    }
    async fn release(&self, _lease: &StoredDeviceLease, _options: DeviceReleaseOptions) -> rt::Result<()> {
        Ok(())
    }
    async fn run(&self, _command: DeviceHostTool, _args: &[String], _options: DeviceRunOptions) -> rt::Result<DeviceCommandResult> {
        self.refusal()
    }
    async fn upload_file(&self, _stream: Readable, _name: &str, _signal: Option<&AbortSignal>) -> rt::Result<DeviceUploadedFile> {
        self.refusal()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |()| listener())
    }
    async fn dispose(&self) -> rt::Result<()> {
        self.events.remove_all();
        Ok(())
    }
}
