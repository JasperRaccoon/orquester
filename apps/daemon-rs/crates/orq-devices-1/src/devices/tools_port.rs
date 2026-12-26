//! Port of apps/daemon/src/devices/tools-port.ts: what the `devices` MCP tools reach through `DaemonApi` (devices spec §9), the
//! device service's agent-facing operations, always for ONE chat: the calling agent's, taken from its principal by the injected
//! `DaemonApi` (never from arguments).
use super::errors::{DeviceError, devices_disabled};
use super::host::{DeviceImageMimeType, DeviceRentalQuote};
use async_trait::async_trait;
use orq_api_5::api_pkg::{DeviceActionEntry, DeviceActionInput, DeviceHostSummary, DeviceLeaseSummary, DevicePlatform, DevicePortForward, DeviceProfile};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use rt::abort::AbortSignal;
use rt::json::{Map, Value};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::rc::Rc;

/// A refusal written for the agent: `{ ok: false, code, message }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceToolRefusal {
    pub code: String,
    pub message: String,
}

/// An answer (`{ ok: true, value }`) or a refusal written for the agent (the same shape as `DaemonOutcome`).
pub type DeviceOutcome<T> = std::result::Result<T, DeviceToolRefusal>;

/// One device operation's options: who acts (`with_principal` forces the caller's) and its abort.
#[derive(Clone, Debug, Default)]
pub struct DeviceCallOptions {
    pub principal: Option<CallerPrincipal>,
    pub signal: Option<AbortSignal>,
}

/// `list_devices`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolList {
    pub hosts: Vec<DeviceHostSummary>,
    /// The profiles of the enabled platforms.
    pub profiles: Vec<DeviceProfile>,
    pub platforms: Vec<DeviceToolPlatform>,
    /// This chat's leases (lost ones included until they expire).
    pub mine: Vec<DeviceLeaseSummary>,
    /// Other chats' devices: busy.
    pub busy: Vec<DeviceToolBusy>,
}

/// [`DeviceToolList::platforms`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolPlatform {
    pub platform: DevicePlatform,
    pub enabled: bool,
    pub ready: bool,
    pub detail: Option<String>,
}

/// [`DeviceToolList::busy`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolBusy {
    pub key: Option<String>,
    pub platform: DevicePlatform,
    pub name: String,
    pub chat: Option<String>,
}

/// What `open_device` would need before it runs (its spend card): a rental, or nothing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceOpenPlan {
    pub rental: Option<DeviceRentalQuote>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolOpenInput {
    pub platform: DevicePlatform,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// A research host, by id: they open only when named.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fresh: Option<bool>,
    /// The owner approved the rental this open may need (its spend card).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rental_approved: Option<bool>,
}
impl DeviceToolOpenInput {
    /// `{ platform }`.
    pub fn new(platform: DevicePlatform) -> Self {
        Self { platform, profile: None, host_id: None, app: None, fresh: None, rental_approved: None }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolOpenResult {
    pub lease: DeviceLeaseSummary,
    /// False when the wait ran out while the device was still starting (`lease.state` is `starting`).
    pub ready: bool,
    /// What it is doing now, when not ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    /// A note (the `app` could not be launched, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// What the owner must know about the research host it runs on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// [`DeviceToolActionResult::image`]: a screenshot, base64, already capped for an MCP image block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolImage {
    pub mime_type: DeviceImageMimeType,
    pub base64: String,
    #[serde(with = "rt::serde_ext::int")]
    pub width: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub height: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolActionResult {
    pub lease: DeviceLeaseSummary,
    pub entry: DeviceActionEntry,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<DeviceToolImage>,
    /// The kept screenshot's id (`deviceRef.screenshotId`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolInstallInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// An absolute host path (the tool resolved a relative one against the chat's cwd).
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolInstallResult {
    pub lease: DeviceLeaseSummary,
    pub app_id: Option<String>,
    pub summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolCloseInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shutdown: Option<bool>,
}

/// What [`DeviceToolsPort::tool_close`] answers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolCloseResult {
    pub lease: DeviceLeaseSummary,
}

rt::string_enum! {
    /// [`DeviceToolForwardInput::action`].
    pub enum DeviceToolForwardAction {
        List = "list",
        Add = "add",
        Remove = "remove",
    }
}

/// `device_forward_port`: one of this chat's device's port forwards to its project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolForwardInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub action: DeviceToolForwardAction,
    /// The port on the device's `localhost` (add, remove).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_port: Option<i64>,
    /// The project's port (add; default: `device_port`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_port: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolForwardResult {
    pub lease: DeviceLeaseSummary,
    pub forwards: Vec<DevicePortForward>,
}

/// The device service's agent operations (implemented by `DeviceService`). They fail with `DeviceError`s.
#[async_trait(?Send)]
pub trait DeviceToolsPort {
    fn tool_list(&self, thread_id: &str) -> rt::Result<DeviceToolList>;
    fn tool_plan_open(&self, thread_id: &str, platform: DevicePlatform) -> rt::Result<DeviceOpenPlan>;
    async fn tool_open(&self, thread_id: &str, input: DeviceToolOpenInput, signal: &AbortSignal) -> rt::Result<DeviceToolOpenResult>;
    async fn tool_action(&self, thread_id: &str, device: Option<&str>, input: DeviceActionInput, signal: &AbortSignal) -> rt::Result<DeviceToolActionResult>;
    async fn tool_install(&self, thread_id: &str, input: DeviceToolInstallInput, signal: &AbortSignal) -> rt::Result<DeviceToolInstallResult>;
    async fn tool_close(&self, thread_id: &str, input: DeviceToolCloseInput) -> rt::Result<DeviceToolCloseResult>;
    async fn tool_forward(&self, thread_id: &str, input: DeviceToolForwardInput) -> rt::Result<DeviceToolForwardResult>;
}

/// Run one tool operation for the calling agent's chat: refuses callers that are not an agent chat, and turns a `DeviceError`
/// into an outcome. Anything else is logged and answered `INTERNAL` (its text may name host paths).
///
/// `run` gets the port, the calling chat's id and the call's signal (one nothing aborts when the options have none).
pub async fn run_device_tool<T, F, Fut>(port: Option<Rc<dyn DeviceToolsPort>>, opts: Option<&DeviceCallOptions>, run: F) -> DeviceOutcome<T>
where
    F: FnOnce(Rc<dyn DeviceToolsPort>, String, AbortSignal) -> Fut,
    Fut: Future<Output = rt::Result<T>>,
{
    let Some(port) = port else { return Err(DeviceToolRefusal { code: "DEVICES_DISABLED".into(), message: devices_disabled().message }) };
    let Some(CallerPrincipal::Agent(principal)) = opts.and_then(|opts| opts.principal.as_ref()) else {
        return Err(DeviceToolRefusal { code: "PERMISSION_DENIED".into(), message: "The device tools are for agent chats only.".into() });
    };
    let signal = opts.and_then(|opts| opts.signal.clone()).unwrap_or_else(AbortSignal::never);
    run(port, principal.thread_id.clone(), signal).await.map_err(|error| {
        if let Some(refusal) = error.downcast_ref::<DeviceError>() {
            return DeviceToolRefusal { code: refusal.code.as_str().to_owned(), message: refusal.message.clone() };
        }
        rt::console::error(&format!("[devices] a device tool failed {error:?}"));
        DeviceToolRefusal { code: "INTERNAL".into(), message: "The device operation failed.".into() }
    })
}
