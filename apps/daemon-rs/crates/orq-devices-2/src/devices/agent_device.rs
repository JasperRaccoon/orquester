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
use super::toolchain::{DeviceToolName, DeviceToolchain};
use async_trait::async_trait;
use bytes::Bytes;
use indexmap::IndexMap;
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use orq_devices_1::devices::host::{AgentDeviceCommand, DeviceHost};
use rt::abort::AbortSignal;
use rt::fs::{self, RmOptions, WriteFileOptions};
use rt::json::{self, Map, Value};
use rt::path::join;
use rt::process::{SIGKILL, SIGTERM, SpawnOptions, Stdio, spawn};
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Env, Error, ErrorClass, num, str16};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::os::fd::RawFd;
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

const AGENT_DEVICE_DEFAULT_TIMEOUT_MS: i64 = 60_000;
const STDOUT_CAP: usize = 8 * 1024 * 1024;
const STDERR_CAP: usize = 256 * 1024;
const KILL_GRACE_MS: i64 = 3_000;

/// The agent-device session for one chat's lease of one device: `orq-<16 hex>`.
pub fn agent_device_session(thread_id: &str, host_id: &str, device_id: &str) -> String {
    let digest = rt::crypto::sha256().update(json::stringify(&[thread_id, host_id, device_id])).digest_hex();
    format!("orq-{}", &digest[..16])
}

/// What [`agent_device_argv`] puts together.
struct ArgvInput<'a> {
    prefix: Vec<String>,
    config_path: &'a str,
    session: &'a str,
    platform: &'a str,
    device_id: &'a str,
    command: &'a str,
    args: &'a [String],
}

/// The full argument list (after the executable): the command's prefix, the pinned global flags, then the command.
fn agent_device_argv(input: ArgvInput<'_>) -> Vec<String> {
    let (platform, device_flag) = if input.platform == "ios" { ("ios", "--udid") } else { ("android", "--serial") };
    let flags = ["--config", input.config_path, "--session", input.session, "--platform", platform, device_flag, input.device_id, "--json", input.command];
    let mut argv = input.prefix;
    argv.extend(flags.map(str::to_owned));
    argv.extend_from_slice(input.args);
    argv
}

/// The daemon variables a run inherits (as `android/env.rs`): the path, locale, time zone and the user's home and temp dirs.
/// Nothing else of the daemon's environment (its secrets, provider keys, `AGENT_DEVICE_*` overrides) reaches the CLI.
const AGENT_DEVICE_ENV_PASSTHROUGH: &[&str] =
    &["PATH", "HOME", "USER", "LOGNAME", "TMPDIR", "LANG", "LANGUAGE", "LC_ALL", "LC_CTYPE", "LC_MESSAGES", "TZ", "TERM", "SHELL", "XDG_RUNTIME_DIR"];

/// The environment a run gets: the allowlisted daemon variables, then the host's additions (`AgentDeviceCommand::env`).
fn agent_device_env(base: &Env, extra: IndexMap<String, String>) -> Env {
    let mut env = Env::new();
    for key in AGENT_DEVICE_ENV_PASSTHROUGH {
        if let Some(value) = base.get(*key) {
            env.insert((*key).to_owned(), value.clone());
        }
    }
    env.insert("NO_COLOR".to_owned(), "1".to_owned());
    env.insert("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned());
    env.extend(extra);
    env
}

/// Parse a `--json` answer (the whole stdout, or its last JSON object).
fn parse_agent_device_json(stdout: &str) -> Option<Value> {
    let text = str16::trim(stdout);
    if text.is_empty() {
        return None;
    }
    json::parse(text).ok().or_else(|| json::parse(&text[text.rfind("\n{")? + 1..]).ok())
}

/// Absolute host paths in a message become `<path>` (URLs are left alone).
fn redact_paths(text: &str) -> String {
    rt::re!(r"(?<![:\w/.~-])\/(?:[\w.@~-]+\/)+[\w.@~-]*", "g").replace(text, "<path>")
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
        props.extend(self.details.iter().map(|details| ("details".to_owned(), details.clone().into())));
        props
    }
    fn class_name(&self) -> Cow<'static, str> {
        "AgentDeviceError".into()
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["code", "status", "name", "cliCode", "reason", "details"]
    }
}

const STALE_REF_REASONS: &[&str] = &["plain_ref_requires_complete_frame", "ref_frame_expired", "ref_not_found", "stale_ref"];

/// A value TS takes as an object: a list too, none of whose fields it then finds.
fn object_of(value: Option<&Value>) -> Option<Map<String, Value>> {
    match value? {
        Value::Object(map) => Some(map.clone()),
        Value::Array(_) => Some(Map::new()),
        _ => None,
    }
}

/// The `data` of a successful run, or the refusal as an [`AgentDeviceError`] written for the agent.
pub fn agent_device_data(result: &AgentDeviceResult, command: &str) -> rt::Result<Map<String, Value>> {
    let json = result.json.as_ref().unwrap_or(&Value::Null);
    let success = json::get_bool(json, &["success"]);
    if success == Some(true) {
        let data = json::get(json, &["data"]);
        return Ok(if command == "batch" { batch_step_data(data) } else { object_of(data).unwrap_or_default() });
    }
    if let Some(error) = json::get(json, &["error"]).filter(|error| success == Some(false) && json::truthy(error)) {
        let text_at = |path: &[&str]| json::get_str(error, path);
        let cli_code = text_at(&["code"]).map(str::to_owned);
        let reason = text_at(&["details", "reason"]).map(str::to_owned);
        let mut text = text_at(&["message"]).map_or_else(|| format!("{command} failed"), str::to_owned);
        // A one-step batch (`type`/`wait` text through stdin) fails in the step's own words.
        if command == "batch" {
            text = rt::re!(r"^Batch failed at step \d+ \([\w-]+\): ").replace(&text, "");
        }
        let message = clip(&redact_paths(&text));
        let hint = text_at(&["hint"]).map(|hint| clip(&redact_paths(hint)));
        let details = object_of(json::get(error, &["details"]));
        let error = classify(cli_code.as_deref(), reason.as_deref(), &message, hint.as_deref());
        return Err(AgentDeviceError { error, cli_code, reason, details }.into());
    }
    if result.exit_code == 0 {
        return Ok(Map::new());
    }
    let line = str16::trim(&result.stderr).split('\n').rfind(|line| !line.is_empty()).map_or_else(|| format!("exit code {}", result.exit_code), str::to_owned);
    let message = format!("agent-device {command} failed: {}", clip(&redact_paths(&line)));
    Err(AgentDeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, message, None, None, None).into())
}

/// A one-step batch's answer: the step's own data (`results[0].data`, or the result itself).
fn batch_step_data(data: Option<&Value>) -> Map<String, Value> {
    let Some(first) = data.and_then(|data| json::get_array(data, &["results"])?.first()) else { return Map::new() };
    object_of(json::get(first, &["data"])).or_else(|| object_of(Some(first))).unwrap_or_default()
}

fn classify(cli_code: Option<&str>, reason: Option<&str>, message: &str, hint: Option<&str>) -> DeviceError {
    use DeviceErrorCodeOrGeneric::{DeviceBusy, DeviceLost, InvalidArgument, Unavailable};
    let with_hint = hint.filter(|hint| !hint.is_empty()).map_or_else(|| message.to_owned(), |hint| format!("{message} ({hint})"));
    if reason.is_some_and(|reason| STALE_REF_REASONS.contains(&reason))
        || cli_code == Some("ELEMENT_NOT_FOUND")
        || rt::re!(r"\bref @?e\d+\b.*(expired|needs a complete snapshot|not found)", "i").test(message)
    {
        return DeviceError::new(InvalidArgument, format!("{message}. Take a new snapshot (device_action {{action:\"snapshot\"}}) and use its refs."));
    }
    match cli_code {
        Some("SESSION_NOT_FOUND") => DeviceError::new(Unavailable, format!("{message} Open an app with device_action {{action:\"open_app\"}} first.")),
        Some("INVALID_ARGS" | "UNSUPPORTED_OPERATION" | "UNSUPPORTED_PLATFORM") => DeviceError::new(InvalidArgument, with_hint),
        Some("DEVICE_NOT_FOUND") => DeviceError::new(DeviceLost, format!("The device is gone ({message}). Call open_device again.")),
        Some("DEVICE_IN_USE") => DeviceError::new(DeviceBusy, with_hint),
        Some("UNAUTHORIZED" | "ECONNREFUSED") => {
            DeviceError::new(Unavailable, "The device host's automation service is not answering. Try again shortly, or ask the owner to check Settings → Devices.")
        }
        _ => DeviceError::new(Unavailable, with_hint),
    }
}

const CLIP: usize = 600;

fn clip(text: &str) -> String {
    if str16::len(text) > CLIP { format!("{}…", str16::slice(text, 0, CLIP as i64 - 1)) } else { text.to_owned() }
}

/// How to run the CLI for a host: its own command, else the toolchain's pinned install under Node.
fn command_for(host: &dyn DeviceHost, toolchain: &dyn DeviceToolchain) -> rt::Result<AgentDeviceCommand> {
    if let Some(own) = host.agent_device_command() {
        return Ok(own);
    }
    if let Some(error) = host.agent_device_command_error() {
        return Err(error);
    }
    let bin = toolchain.tool_bin(DeviceToolName::AgentDevice).filter(|bin| !bin.is_empty());
    let bin = bin.ok_or_else(|| unavailable("agent-device is not installed on this machine yet. Ask the owner to set devices up in Settings → Devices."))?;
    // Not resolved: run the bin itself.
    let entry = fs::sync::realpath(&bin).unwrap_or(bin);
    Ok(if rt::re!(r"\.(?:mjs|cjs|js)$").test(&entry) {
        AgentDeviceCommand { command: rt::process::node_path(), args: vec![entry], ..Default::default() }
    } else {
        AgentDeviceCommand { command: entry, ..Default::default() }
    })
}

fn unavailable(message: impl Into<String>) -> Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, message).into()
}
fn cancelled() -> Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::Cancelled, "The request was cancelled.").into()
}

struct Client(AgentDeviceDeps);
#[async_trait(?Send)]
impl AgentDeviceClient for Client {
    async fn run(&self, target: &AgentDeviceTarget, command: &str, args: &[String], options: AgentDeviceRunOptions) -> rt::Result<AgentDeviceResult> {
        let AgentDeviceTarget { host, lease } = target;
        let Some(device_id) = &lease.device_id else {
            return Err(unavailable("The device is still starting. Call list_devices to see when it is ready."));
        };
        let Some(config_path) = host.agent_device_config_path().filter(|path| !path.is_empty()) else {
            return Err(unavailable(format!("{} is not ready to drive devices yet. Try again shortly.", host.label())));
        };
        let cli = command_for(&**host, &*self.0.toolchain)?;
        let session = options.session.clone().unwrap_or_else(|| agent_device_session(&lease.thread_id, &lease.host_id, device_id));
        let argv = agent_device_argv(ArgvInput {
            prefix: cli.args,
            config_path: &config_path,
            session: &session,
            platform: &lease.platform,
            device_id,
            command,
            args,
        });
        run_process(&cli.command, &argv, agent_device_env(&self.0.env, cli.env), command, options).await
    }
}

/// The client that runs the CLI: the host's own command, else the toolchain's pinned install under this Node.
pub fn create_agent_device_client(deps: AgentDeviceDeps) -> Rc<dyn AgentDeviceClient> {
    Rc::new(Client(deps))
}

/// `stdin` as an unlinked 0600 file, open for reading. Not a pipe: the children's pipes are socketpairs, and opening `/dev/stdin`
/// on a socket fails (ENXIO); `batch --steps-file /dev/stdin` reads it that way.
fn stdin_file(text: &str) -> rt::Result<RawFd> {
    let dir = fs::sync::mkdtemp(&join(&[&rt::os::tmpdir(), "orq-agent-device-"]))?;
    let path = join(&[&dir, "stdin"]);
    let opened = fs::sync::write_file_with(&path, text, WriteFileOptions::new().mode(0o600)).and_then(|()| fs::sync::open(&path, "r"));
    fs::sync::rm(&dir, RmOptions::RECURSIVE_FORCE)?;
    opened
}

/// One output stream, kept up to a cap.
#[derive(Default)]
struct Capture {
    chunks: RefCell<Vec<u8>>,
    truncated: Cell<bool>,
}
impl Capture {
    fn push(&self, chunk: &Bytes, cap: usize) {
        let mut kept = self.chunks.borrow_mut();
        if kept.len() >= cap {
            self.truncated.set(true);
            return;
        }
        let room = cap - kept.len();
        kept.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    fn text(&self) -> String {
        rt::buffer::into_utf8(self.chunks.take())
    }
}

/// One running CLI.
#[derive(Default)]
struct Run {
    out: Capture,
    err: Capture,
    failure: RefCell<Option<Error>>,
    timer: RefCell<Option<Timer>>,
    kill_timer: RefCell<Option<Timer>>,
    abort: RefCell<Option<(AbortSignal, u64)>>,
}
impl Run {
    /// Nothing bounds the run any more: it settled.
    fn release(&self) {
        for timer in [&self.timer, &self.kill_timer] {
            if let Some(timer) = timer.take() {
                timer.clear();
            }
        }
        if let Some((signal, id)) = self.abort.take() {
            signal.off(id);
        }
    }
}

/// Spawn without a shell, bounded by the timeout, the abort and the output caps.
async fn run_process(executable: &str, argv: &[String], env: Env, label: &str, options: AgentDeviceRunOptions) -> rt::Result<AgentDeviceResult> {
    if options.signal.aborted() {
        return Err(cancelled());
    }
    let could_not_start = |error: &Error| unavailable(format!("agent-device could not start ({}).", error.code().unwrap_or("error")));
    let stdin_fd = options.stdin.as_deref().map(stdin_file).transpose().map_err(|error| could_not_start(&error))?;
    let stdio = [stdin_fd.map_or(Stdio::Ignore, Stdio::Fd), Stdio::Pipe, Stdio::Pipe].into();
    let child = spawn(executable, argv, SpawnOptions { env: Some(env), stdio, ..Default::default() });
    if let Some(fd) = stdin_fd {
        // The child holds its own copy.
        fs::sync::close(fd)?;
    }
    let child = child.map_err(|error| could_not_start(&error))?;
    let done = Deferred::<rt::Result<AgentDeviceResult>>::new();
    let run = Rc::new(Run::default());
    let stop: Rc<dyn Fn(Error)> = Rc::new({
        let (child, run) = (child.clone(), Rc::downgrade(&run));
        move |error| {
            let Some(run) = run.upgrade() else { return };
            if run.failure.borrow().is_some() {
                return;
            }
            run.failure.replace(Some(error));
            child.kill(SIGTERM);
            let child = child.clone();
            let timer = set_timeout(KILL_GRACE_MS, move || {
                child.kill(SIGKILL);
            });
            run.kill_timer.replace(Some(timer.unref()));
        }
    });
    let timeout_ms = options.timeout_ms.unwrap_or(AGENT_DEVICE_DEFAULT_TIMEOUT_MS);
    let timer = set_timeout(timeout_ms, {
        let (stop, seconds) = (stop.clone(), num::to_string(num::round(timeout_ms as f64 / 1000.0)));
        let message = format!("agent-device {label} timed out after {seconds} s. Try again, or take a snapshot to see the device's state.");
        move || stop(unavailable(message))
    });
    run.timer.replace(Some(timer.unref()));
    let id = options.signal.on_abort(move |_| stop(cancelled()));
    run.abort.replace(Some((options.signal, id)));
    let r = run.clone();
    child.stdout().on_data(move |chunk| r.out.push(chunk, STDOUT_CAP));
    let r = run.clone();
    child.stderr().on_data(move |chunk| r.err.push(chunk, STDERR_CAP));
    let (r, d) = (run.clone(), done.clone());
    child.once_error(move |error| {
        if d.is_settled() {
            return;
        }
        r.release();
        d.reject(if error.code() == Some("ENOENT") {
            unavailable("agent-device is not installed on this machine. Ask the owner to set devices up in Settings → Devices.")
        } else {
            unavailable(format!("agent-device could not start ({}).", error.code().unwrap_or("error")))
        });
    });
    let d = done.clone();
    child.once_close(move |code, signal| {
        if d.is_settled() {
            return;
        }
        run.release();
        if let Some(failure) = run.failure.take() {
            d.reject(failure);
            return;
        }
        let stdout = run.out.text();
        d.resolve(Ok(AgentDeviceResult {
            exit_code: code.unwrap_or(if signal.is_some() { 1 } else { 0 }),
            stderr: run.err.text(),
            json: parse_agent_device_json(&stdout),
            stdout,
            truncated: run.out.truncated.get() || run.err.truncated.get(),
        }));
    });
    done.promise().await
}
