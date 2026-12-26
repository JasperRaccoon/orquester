//! Port of apps/daemon/src/devices/agent-device.ts: Callstack's `agent-device` CLI, run by the daemon for one leased device
//! (devices spec §4, §9).
//!
//! Every call is `<command> <args…> --config <host config> --session orq-<hash> --platform … --udid|--serial <device> --json
//! <agent-device command> <its args>`:
//!
//! - the global flags come first, so a `--` before user text (`type -- "--x"`) cannot swallow them;
//! - `--config` is the host's file pinned to its agent-device daemon (`DeviceHost::agent_device_config_path`, 0600, its token
//!   inside): a token is never in argv, and only an allowlist of the daemon's environment is inherited: no daemon secret, no
//!   `AGENT_DEVICE_*` retarget;
//! - `--session` is stable per chat, host and device ([`agent_device_session`]);
//! - no shell; a timeout, the caller's abort, and output caps bound every run.
//!
//! [`agent_device_data`] turns a run's `--json` answer into its `data` or a `DeviceError` written for the agent (no host paths).
use super::toolchain::DeviceToolchain;
use async_trait::async_trait;
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use orq_devices_1::devices::host::DeviceHost;
use rt::abort::AbortSignal;
use rt::json::{Map, Value};
use rt::{Env, ErrorClass};
use std::borrow::Cow;
use std::ops::Deref;
use std::rc::Rc;

/// The device a run is for (also the action executor's `DeviceActionContext`).
#[derive(Clone)]
pub struct AgentDeviceTarget {
    pub host: Rc<dyn DeviceHost>,
    /// A `ready` lease (its `device_id` set).
    pub lease: StoredDeviceLease,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentDeviceResult {
    pub exit_code: i64,
    pub stdout: String,
    pub stderr: String,
    /// The parsed `--json` output, when the command printed one.
    pub json: Option<Value>,
    /// An output stream hit its cap (the rest was dropped).
    pub truncated: bool,
}

/// The options of [`AgentDeviceClient::run`].
#[derive(Clone, Default)]
pub struct AgentDeviceRunOptions {
    pub signal: AbortSignal,
    /// Absent: 60 s.
    pub timeout_ms: Option<i64>,
    /// Written to the CLI's stdin (`fill --text-stdin`: text stays out of argv).
    pub stdin: Option<String>,
    /// Another session than the lease's (only to close a stale Orquester session holding the device).
    pub session: Option<String>,
}

#[async_trait(?Send)]
pub trait AgentDeviceClient {
    /// Run `agent-device <command> …args` for the target's device. Rejects only when it could not run (missing, timeout, abort).
    async fn run(&self, target: &AgentDeviceTarget, command: &str, args: &[String], options: AgentDeviceRunOptions) -> rt::Result<AgentDeviceResult>;
    /// Warm up a freshly ready host (iOS: build the XCTest runner) so the first snapshot is fast. Optional in TS: does nothing here
    /// unless the client has it.
    async fn prepare(&self, _host: &Rc<dyn DeviceHost>, _signal: &AbortSignal) -> rt::Result<()> {
        Ok(())
    }
}

/// What [`create_agent_device_client`] needs.
#[derive(Clone)]
pub struct AgentDeviceDeps {
    pub toolchain: Rc<dyn DeviceToolchain>,
    pub env: Env,
}

/// The agent-device session for one chat's lease of one device: `orq-<16 hex>`.
pub fn agent_device_session(thread_id: &str, host_id: &str, device_id: &str) -> String {
    todo!()
}

/// agent-device refused: its code (`SESSION_NOT_FOUND`, …) and reason are kept for the caller's recovery. `extends DeviceError`:
/// derefs to it, and `error.downcast_ref::<DeviceError>()` finds it.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentDeviceError {
    pub error: DeviceError,
    pub cli_code: Option<String>,
    pub reason: Option<String>,
    /// agent-device's `details` (`DEVICE_IN_USE` names the holding `session`).
    pub details: Option<Map<String, Value>>,
}
impl AgentDeviceError {
    pub fn new(code: impl Into<DeviceErrorCodeOrGeneric>, message: impl Into<String>, cli_code: Option<String>, reason: Option<String>, details: Option<Map<String, Value>>) -> Self {
        Self { error: DeviceError::new(code, message), cli_code, reason, details }
    }
}
impl Deref for AgentDeviceError {
    type Target = DeviceError;
    fn deref(&self) -> &DeviceError {
        &self.error
    }
}
impl ErrorClass for AgentDeviceError {
    fn name(&self) -> Cow<'static, str> {
        self.error.name()
    }
    fn message(&self) -> String {
        self.error.message.clone()
    }
    fn code(&self) -> Option<String> {
        self.error.code()
    }
    fn base(&self) -> Option<&dyn ErrorClass> {
        Some(&self.error)
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = self.error.props();
        props.insert("cliCode".into(), self.cli_code.clone().into());
        props.insert("reason".into(), self.reason.clone().into());
        props.insert("details".into(), self.details.clone().map_or(Value::Null, Value::Object));
        props
    }
}

/// The `data` of a successful run, or the refusal as an [`AgentDeviceError`] written for the agent.
pub fn agent_device_data(result: &AgentDeviceResult, command: &str) -> rt::Result<Map<String, Value>> {
    todo!()
}

/// The client that runs the CLI: the host's own command, else the toolchain's pinned install under this Node.
pub fn create_agent_device_client(deps: AgentDeviceDeps) -> Rc<dyn AgentDeviceClient> {
    todo!()
}
