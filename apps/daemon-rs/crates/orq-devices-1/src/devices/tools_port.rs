//! Port of apps/daemon/src/devices/tools-port.ts: what the `devices` MCP tools reach through `DaemonApi` (devices spec §9), the
//! device service's agent-facing operations, always for ONE chat: the calling agent's, taken from its principal by the injected
//! `DaemonApi` (never from arguments).
//!
//! The types its signatures name live in the contracts crate, below the `DaemonApi` seam.
use super::errors::{DeviceError, devices_disabled};
use async_trait::async_trait;
use orq_api_5::api_pkg::{DeviceActionInput, DevicePlatform};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use rt::abort::AbortSignal;
use std::future::Future;
use std::rc::Rc;

pub use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonOutcome as DeviceOutcome, DaemonRefusal as DeviceToolRefusal, DeviceCallOptions, DeviceOpenPlan, DeviceToolActionResult, DeviceToolBusy,
    DeviceToolCloseInput, DeviceToolCloseResult, DeviceToolForwardAction, DeviceToolForwardInput, DeviceToolForwardResult, DeviceToolImage,
    DeviceToolInstallInput, DeviceToolInstallResult, DeviceToolList, DeviceToolOpenInput, DeviceToolOpenResult, DeviceToolPlatform,
};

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
