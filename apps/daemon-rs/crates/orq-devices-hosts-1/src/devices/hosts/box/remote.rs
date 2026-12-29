//! Port of apps/daemon/src/devices/hosts/box/remote.ts: what a box device host runs in its box, over `BoxConnection` (never SSH,
//! never a shell around a secret). Where the device state lives, the probe, the pinned-tool install, the hub's and the agent-device
//! daemon's start commands, and a bounded `exec` helper.
//!
//! Secrets: the hub's session token and the agent-device daemon's token are generated in the box (expo-device-hub's
//! `--require-token` mints its own; agent-device writes `daemon.json`, 0600) and read back over the box link into daemon memory.
//! Neither ever appears in a process argument, an env var the daemon sets, or a log line; the hub's stdout (its startup link carries
//! the token) goes to /dev/null.
use orq_api_5::api_pkg::DevicePlatform;
use orq_api_5::api_pkg::BoxDetachSpec;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxExecOptions, BoxProcess, BoxProcessExt, BoxWriteFileOptions};
use orq_boxes_github_1::boxes::github::device_cache::{BOX_DEVICES_DIR, DEVICE_TOOL_VERSIONS};
use orq_devices_1::devices::toolchain::npm_tools::{BOX_TOOLS_LOCK, NPM_CI_SCRIPT, lock_pins};
use indexmap::{IndexMap, IndexSet};
use rt::abort::AbortSignal;
use rt::path::posix;
use rt::process::SIGKILL;
use rt::stream::Readable;
use rt::string_decoder::StringDecoder;
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Env, Error, Promise, json, num, str16};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;

/// The detached `orq-agent` process id of the hub.
pub const HUB_PROC_ID: &str = "orq-devices-hub";
/// The hub's ring buffer in `orq-agent` (stderr only: stdout goes to /dev/null).
pub const HUB_BUFFER_BYTES: i64 = 256 * 1024;
/// serve-sim H.264 fails in Apple VMs; MJPEG at this size and quality is ~2 Mbit/s at 5–7 fps.
pub const IOS_VM_STREAM_FLAGS: &[&str] = &["--transport", "mjpeg", "--max-dimension", "1000", "--mjpeg-quality", "0.6"];
/// Physical Macs encode H.264 in hardware.
pub const IOS_HARDWARE_STREAM_FLAGS: &[&str] = &["--transport", "h264"];

/// Where a box keeps its device state (tools, hub and agent-device state, uploads).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteLayout {
    pub root: String,
    /// npm prefix of the pinned tools (the device-tools cache restores it on Blacksmith).
    pub tools: String,
    /// `EXPO_DEVICE_HUB_STATE_DIR`: the hub writes `server-<port>.json` (pid, port, token; 0600) here.
    pub hub_state: String,
    /// `AGENT_DEVICE_STATE_DIR`: `daemon.json` (port, token; 0600).
    pub agent_state: String,
    /// Builds streamed in by `upload_file`.
    pub uploads: String,
    pub hub_entry: String,
    pub agent_device_entry: String,
}

/// The layout of a box of `provider` whose user's home is `home`. Blacksmith boxes use [`BOX_DEVICES_DIR`] (the workflow's paths step
/// makes it the runner user's and the device caches restore there); the owner's own machines (`byo`) use `~/.orquester/devices` (no
/// root needed).
pub fn remote_layout(provider: &str, home: &str) -> RemoteLayout {
    let root = if provider == "byo" { posix::join(&[home, ".orquester", "devices"]) } else { BOX_DEVICES_DIR.to_owned() };
    let tools = posix::join(&[&root, "tools"]);
    RemoteLayout {
        hub_state: posix::join(&[&root, "hub"]),
        agent_state: posix::join(&[&root, "agent-device"]),
        uploads: posix::join(&[&root, "uploads"]),
        hub_entry: posix::join(&[&tools, "node_modules", "expo-device-hub", "dist", "server", "cli.mjs"]),
        agent_device_entry: posix::join(&[&tools, "node_modules", "agent-device", "bin", "agent-device.mjs"]),
        root,
        tools,
    }
}

// Probe

/// Prints `key=value` lines: the PATH processes get (the usual Homebrew and user dirs first), Node, npm, the OS, whether it is a VM
/// (`kern.hv_vmm_present`, macOS), Xcode and `simctl`, the `xcode-select` path and developer mode (macOS), CPUs, memory and free disk
/// under the home, and KVM (Linux). No secrets; constants only.
pub const PROBE_SCRIPT: &str = r#"PATH="$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
export PATH
printf 'path=%s\n' "$PATH"
printf 'os=%s\n' "$(uname -s)"
node=$(command -v node 2>/dev/null || true)
printf 'node=%s\n' "$node"
if [ -n "$node" ]; then printf 'node_version=%s\n' "$("$node" --version 2>/dev/null)"; fi
printf 'npm=%s\n' "$(command -v npm 2>/dev/null || true)"
if [ "$(uname -s)" = Darwin ]; then
  printf 'vm=%s\n' "$(sysctl -n kern.hv_vmm_present 2>/dev/null)"
  printf 'xcode=%s\n' "$(xcodebuild -version 2>/dev/null | tr '\n' ' ')"
  if xcrun simctl help > /dev/null 2>&1; then echo simctl=1; else echo simctl=0; fi
  printf 'xcode_path=%s\n' "$(xcode-select -p 2>/dev/null)"
  if command -v DevToolsSecurity > /dev/null 2>&1; then
    if DevToolsSecurity -status 2>/dev/null | grep -q enabled; then echo devtools=1; else echo devtools=0; fi
  fi
  printf 'cpus=%s\n' "$(sysctl -n hw.ncpu 2>/dev/null)"
  vm_stat 2>/dev/null | awk '/page size of/ { for (i = 1; i <= NF; i++) if ($i ~ /^[0-9]+$/) size = $i } /^Pages (free|inactive|speculative):/ { gsub(/[.]/, "", $NF); pages += $NF } END { if (size > 0) print "mem_free_bytes=" pages * size }'
else
  printf 'cpus=%s\n' "$(nproc 2>/dev/null)"
  if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then echo kvm=1; else echo kvm=0; fi
fi
df -Pk "$HOME" 2>/dev/null | awk 'NR == 2 { print "disk_free_kb=" $4 }'
"#;

/// What [`PROBE_SCRIPT`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteProbe {
    pub path: String,
    pub os: String,
    pub node_path: Option<String>,
    /// Major version; `None` when there is no Node.
    pub node_major: Option<i64>,
    pub node_version: Option<String>,
    pub npm_path: Option<String>,
    /// macOS: whether it is a virtual machine (no hardware H.264 encoder); `None` when unknown.
    pub vm: Option<bool>,
    /// macOS: `Xcode 26.6 Build version 17E202`.
    pub xcode: Option<String>,
    pub simctl: bool,
    pub kvm: Option<bool>,
    /// macOS: `xcode-select -p`; `None` when unknown.
    pub xcode_path: Option<String>,
    /// macOS: developer mode (`DevToolsSecurity -status`); `None` when unknown.
    pub dev_tools: Option<bool>,
    /// Logical CPUs; `None` when unknown.
    pub cpus: Option<i64>,
    /// macOS: free + inactive + speculative memory (`vm_stat`); `None` when unknown.
    pub mem_free_bytes: Option<i64>,
    /// Free disk under the home; `None` when unknown.
    pub disk_free_bytes: Option<i64>,
}

/// The `key=value` lines a probe printed; a repeated key keeps its last value.
pub fn probe_values(stdout: &str) -> IndexMap<&str, &str> {
    let pairs = rt::re!(r"\r?\n").split(stdout).into_iter().filter_map(|line| line.split_once('=')).filter(|(key, _)| !key.is_empty());
    pairs.map(|(key, value)| (key, str16::trim(value))).collect()
}

/// Reads [`PROBE_SCRIPT`]'s output.
pub fn parse_probe(stdout: &str) -> RemoteProbe {
    let values = probe_values(stdout);
    let raw = |key: &str| values.get(key).copied();
    let text = |key: &str| raw(key).filter(|value| !value.is_empty()).map(str::to_owned);
    let flag = |key: &str| match raw(key) {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    };
    let node_version = text("node_version");
    RemoteProbe {
        path: text("path").unwrap_or_else(|| "/usr/bin:/bin:/usr/sbin:/sbin".to_owned()),
        os: text("os").unwrap_or_else(|| "unknown".to_owned()),
        node_path: text("node"),
        node_major: node_version.as_deref().and_then(version_major),
        node_version,
        npm_path: text("npm"),
        vm: flag("vm"),
        xcode: text("xcode"),
        simctl: raw("simctl") == Some("1"),
        kvm: flag("kvm"),
        xcode_path: text("xcode_path"),
        dev_tools: flag("devtools"),
        cpus: positive(raw("cpus")).map(|cpus| cpus as i64),
        mem_free_bytes: positive(raw("mem_free_bytes")).map(|bytes| bytes as i64),
        disk_free_bytes: kilobytes(raw("disk_free_kb")),
    }
}

/// `v22.11.0` → 22; `None` when it is no version.
pub fn version_major(version: &str) -> Option<i64> {
    Some(num::number(rt::re!(r"^v?(\d+)\.").exec(version)?.str(1))).filter(|major| major.is_finite()).map(|major| major as i64)
}

fn positive(value: Option<&str>) -> Option<f64> {
    value.filter(|value| !value.is_empty()).map(num::number).filter(|number| number.is_finite() && *number >= 0.0)
}

/// Kilobytes as bytes; `None` when it is no number of them.
pub(super) fn kilobytes(value: Option<&str>) -> Option<i64> {
    positive(value).map(|kb| (kb * 1024.0) as i64)
}

/// The probed PATH with Node's dir first.
pub(super) fn probe_path(node_path: Option<&str>, path: &str) -> String {
    node_path.map_or_else(|| path.to_owned(), |node| format!("{}:{path}", posix::dirname(node)))
}

/// The env every device command in the box runs with: the probed PATH with Node's dir first.
pub fn remote_env(probe: &RemoteProbe) -> Env {
    let path = probe_path(probe.node_path.as_deref(), &probe.path);
    [("PATH", path.as_str()), ("FORCE_COLOR", "0"), ("NO_COLOR", "1")].map(|(key, value)| (key.to_owned(), value.to_owned())).into()
}

// Tools

/// Install the pinned tools into `$TOOLS` the way the cache-warming workflow does (`DEVICE_TOOLS_STEP_SCRIPT`), so a restored cache
/// and an install look the same: from the shipped lockfile [`write_box_tool_locks`] put there, `npm ci --ignore-scripts` (no
/// lifecycle script runs), then the explicit native prebuilds. `$TOOLS` comes from the env; the rest is constant.
pub static INSTALL_TOOLS_SCRIPT: LazyLock<String> = LazyLock::new(|| format!("set -eu\ncd \"$TOOLS\"\n{}", *NPM_CI_SCRIPT));

/// Put the shipped `package.json` + `package-lock.json` of both tools into the box's tools dir (before [`INSTALL_TOOLS_SCRIPT`]).
pub async fn write_box_tool_locks(link: &dyn BoxConnection, tools: &str) -> rt::Result<()> {
    let pins: Vec<(&str, &str)> = DEVICE_TOOL_VERSIONS.iter().map(|(name, version)| (name.as_str(), version.as_str())).collect();
    let Some(lock) = BOX_TOOLS_LOCK.as_ref().filter(|lock| lock_pins(lock, &pins)) else {
        return Err(Error::new("This build ships no lockfile for the pinned device tools."));
    };
    let options = BoxWriteFileOptions { mkdirs: Some(true), mode: Some(0o644) };
    link.write_file(&posix::join(&[tools, "package.json"]), lock.package_json.clone().into(), options.clone()).await?;
    link.write_file(&posix::join(&[tools, "package-lock.json"]), lock.package_lock.clone().into(), options).await
}

/// The installed version of a tool from its `package.json` text.
pub fn installed_tool_version(package_json: Option<&str>) -> Option<String> {
    let parsed = json::parse(package_json.filter(|text| !text.is_empty())?).ok()?;
    json::get_str(&parsed, &["version"]).map(str::to_owned)
}

// The hub and the agent-device daemon

/// The argument of [`hub_command`].
#[derive(Clone, Copy, Debug)]
pub struct HubCommandInput<'a> {
    pub node_path: &'a str,
    pub layout: &'a RemoteLayout,
    pub platform: DevicePlatform,
    pub stream_flags: &'a [&'a str],
    pub env: &'a Env,
}

/// The hub's detached command: `/bin/sh -c 'exec "$@" > /dev/null'` around Node and the hub CLI on a random loopback port with
/// `--require-token` (the startup link on stdout carries the token, so stdout is dropped; stderr stays in `orq-agent`'s buffer). iOS
/// VMs stream MJPEG ([`IOS_VM_STREAM_FLAGS`]).
pub fn hub_command(input: &HubCommandInput<'_>) -> BoxExecOptions {
    let HubCommandInput { node_path, layout, platform, stream_flags, env } = *input;
    let args = ["-c", "exec \"$@\" > /dev/null", HUB_PROC_ID, node_path, &layout.hub_entry, "--port", "0", "--host", "127.0.0.1"];
    let rest = ["--require-token", "--hide-sidebar", "--hide-boot-device", "--platform", platform.as_str()];
    let mut env = env.clone();
    env.insert("EXPO_DEVICE_HUB_STATE_DIR".to_owned(), layout.hub_state.clone());
    BoxExecOptions {
        command: "/bin/sh".to_owned(),
        args: args.iter().chain(&rest).chain(stream_flags).map(|arg| (*arg).to_owned()).collect(),
        cwd: Some(layout.root.clone()),
        env: Some(env),
        env_unset: Some(vec!["EXPO_DEVICE_HUB_SESSION_TOKEN".to_owned(), "EXPO_DEVICE_HUB_BASE_PATH".to_owned()]),
        detach: Some(BoxDetachSpec { proc_id: HUB_PROC_ID.to_owned(), buffer_bytes: Some(HUB_BUFFER_BYTES) }),
        ..Default::default()
    }
}

/// A hub state file (`server-<port>.json`).
#[derive(Clone, PartialEq, Eq)]
pub struct HubState {
    pub pid: i64,
    pub port: i64,
    pub token: Option<String>,
}
/// Without the token.
impl std::fmt::Debug for HubState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubState").field("pid", &self.pid).field("port", &self.port).finish_non_exhaustive()
    }
}

/// A hub state file's text; `None` when it is not one.
pub fn parse_hub_state(text: &str) -> Option<HubState> {
    let value = json::parse(text).ok()?;
    let integer = |key: &str| json::get_num(&value, &[key]).filter(|n| num::is_integer(*n)).map(|n| n as i64);
    Some(HubState { pid: integer("pid")?, port: integer("port")?, token: json::get_str(&value, &["token"]).map(str::to_owned) })
}

/// The env of every agent-device command in the box: our daemon's state dir, HTTP server, no idle exit.
pub fn agent_device_env(layout: &RemoteLayout, env: &Env) -> Env {
    let mut env = env.clone();
    for (key, value) in [
        ("AGENT_DEVICE_STATE_DIR", layout.agent_state.as_str()),
        ("AGENT_DEVICE_DAEMON_SERVER_MODE", "http"),
        // The daemon would exit after 5 idle minutes; the device service owns its life instead.
        ("AGENT_DEVICE_DAEMON_IDLE_TIMEOUT_MS", "0"),
        ("AGENT_DEVICE_NO_UPDATE_NOTIFIER", "1"),
    ] {
        env.insert(key.to_owned(), value.to_owned());
    }
    env
}

/// Node script (`node -e`, entry in `ORQ_AD_ENTRY`), run in the box: reuse a healthy agent-device daemon of the state dir, else start
/// one (`devices --json` starts it detached, in its own session, so it outlives the call) and print `{"httpPort", "token"}` from its
/// `daemon.json`. agent-device has no `daemon start`.
pub const AGENT_DEVICE_START_SCRIPT: &str = r#"
const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const state = process.env.AGENT_DEVICE_STATE_DIR;
const entry = process.env.ORQ_AD_ENTRY;
const file = path.join(state, 'daemon.json');
const read = () => { try { return JSON.parse(fs.readFileSync(file, 'utf8')); } catch { return null; } };
const healthy = async (port) => { try { return (await fetch('http://127.0.0.1:' + port + '/health', { signal: AbortSignal.timeout(3000) })).ok; } catch { return false; } };
(async () => {
  fs.mkdirSync(state, { recursive: true, mode: 0o700 });
  let daemon = read();
  if (daemon && !(Number.isInteger(daemon.httpPort) && await healthy(daemon.httpPort))) {
    spawnSync(process.execPath, [entry, 'daemon', 'stop', '--state-dir', state], { stdio: 'ignore', timeout: 30000 });
    fs.rmSync(file, { force: true });
    daemon = null;
  }
  if (!daemon) {
    const env = { ...process.env };
    delete env.AGENT_DEVICE_DAEMON_BASE_URL; delete env.AGENT_DEVICE_DAEMON_AUTH_TOKEN; delete env.AGENT_DEVICE_CONFIG; delete env.ORQ_AD_ENTRY;
    const run = spawnSync(process.execPath, [entry, 'devices', '--json'], { env, encoding: 'utf8', timeout: 180000 });
    daemon = read();
    if (!daemon) { console.error('agent-device did not start its daemon: ' + String(run.stderr || run.error || '').slice(-1500)); process.exit(1); }
  }
  if (!Number.isInteger(daemon.httpPort) || typeof daemon.token !== 'string' || !await healthy(daemon.httpPort)) { console.error('the agent-device daemon is not healthy'); process.exit(1); }
  process.stdout.write(JSON.stringify({ httpPort: daemon.httpPort, token: daemon.token }) + '\n');
})().catch((error) => { console.error(error && error.message ? error.message : String(error)); process.exit(1); });
"#;

/// What [`AGENT_DEVICE_START_SCRIPT`] prints.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentDeviceStart {
    pub http_port: i64,
    pub token: String,
}
/// Without the token.
impl std::fmt::Debug for AgentDeviceStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentDeviceStart").field("http_port", &self.http_port).finish_non_exhaustive()
    }
}

/// The last line of [`AGENT_DEVICE_START_SCRIPT`]'s output; `None` when it is not its answer.
pub fn parse_agent_device_start(stdout: &str) -> Option<AgentDeviceStart> {
    let line = str16::trim(stdout).rsplit('\n').next().unwrap_or_default();
    let value = json::parse(line).ok()?;
    let http_port = json::get_num(&value, &["httpPort"]).filter(|port| num::is_integer(*port))? as i64;
    let token = json::get_str(&value, &["token"]).filter(|token| !token.is_empty())?.to_owned();
    Some(AgentDeviceStart { http_port, token })
}

// exec

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteResult {
    /// -1 when it was killed.
    pub exit_code: i64,
    pub stdout: String,
    pub stderr: String,
}

/// The options of [`exec_remote`].
#[derive(Clone, Default)]
pub struct ExecRemoteOptions {
    pub signal: Option<AbortSignal>,
    /// Absent or 0: no limit.
    pub timeout_ms: Option<i64>,
    /// Every non-blank output line, of stdout and stderr.
    pub on_line: Option<Rc<dyn Fn(&str)>>,
}

const OUTPUT_MAX: usize = 4 * 1024 * 1024;

/// Output kept so far, and its length in UTF-16 units.
#[derive(Default)]
struct Kept {
    text: RefCell<String>,
    units: Cell<usize>,
}

/// One command of [`exec_remote`].
#[derive(Default)]
struct RemoteRun {
    /// Until it is done: its streams and events come from here.
    proc: RefCell<Option<Rc<dyn BoxProcess>>>,
    stdout: Kept,
    stderr: Kept,
    /// Streams that have not ended.
    open: Cell<i64>,
    /// `Some(None)`: killed.
    exit_code: Cell<Option<Option<i64>>>,
    timer: RefCell<Option<Timer>>,
    abort: RefCell<Option<(AbortSignal, u64)>>,
    on_line: Option<Rc<dyn Fn(&str)>>,
    done: Deferred<rt::Result<RemoteResult>>,
}
impl RemoteRun {
    fn collect(self: &Rc<Self>, stream: &Readable, sink: fn(&Self) -> &Kept) {
        let end: Rc<dyn Fn()> = Rc::new({
            let (run, ended) = (self.clone(), Cell::new(false));
            move || {
                if !ended.replace(true) {
                    run.open.set(run.open.get() - 1);
                    run.maybe_done();
                }
            }
        });
        let on_end = end.clone();
        stream.once_end(move || on_end());
        let on_close = end.clone();
        stream.once_close(move || on_close());
        stream.once_error(move |_| end());
        let (run, decoder, pending) = (self.clone(), RefCell::new(StringDecoder::new()), RefCell::new(String::new()));
        stream.on_data(move |chunk| {
            let text = decoder.borrow_mut().write(chunk);
            let kept = sink(&run);
            if kept.units.get() < OUTPUT_MAX {
                kept.text.borrow_mut().push_str(&text);
                kept.units.set(kept.units.get() + str16::len(&text));
            }
            if let Some(on_line) = &run.on_line {
                let buffer = pending.take() + &text;
                let mut lines = rt::re!(r"\r?\n|\r").split(&buffer);
                pending.replace(lines.pop().unwrap_or_default().to_owned());
                for line in lines {
                    if !str16::trim(line).is_empty() {
                        on_line(line);
                    }
                }
            }
        });
    }
    fn maybe_done(&self) {
        if self.open.get() == 0
            && let Some(code) = self.exit_code.get()
        {
            let result = RemoteResult { exit_code: code.unwrap_or(-1), stdout: self.stdout.text.borrow().clone(), stderr: self.stderr.text.borrow().clone() };
            self.finish(Ok(result));
        }
    }
    fn finish(&self, result: rt::Result<RemoteResult>) {
        if self.done.is_settled() {
            return;
        }
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        if let Some((signal, id)) = self.abort.take() {
            signal.off(id);
        }
        self.done.resolve(result);
        self.proc.take();
    }
}

fn abort_reason(signal: &AbortSignal) -> Error {
    signal.reason().unwrap_or_else(|| Error::named("AbortError", "The operation was aborted."))
}

/// Run a command in the box to completion (never through a shell unless the caller passes `/bin/sh -c` with constant text). It
/// starts now, before the answer is awaited. The exit code is -1 when it was killed; rejects when it could not start, timed out or
/// was aborted (with the signal's reason). `spec`'s own `signal` and `pty` stay unset.
pub fn exec_remote(connection: &dyn BoxConnection, spec: BoxExecOptions, options: ExecRemoteOptions) -> Promise<rt::Result<RemoteResult>> {
    if let Some(signal) = options.signal.as_ref().filter(|signal| signal.aborted()) {
        return Promise::resolved(Err(abort_reason(signal)));
    }
    let label = format!("{} {}", posix::basename(&spec.command), spec.args.first().map_or("", String::as_str));
    let proc = match connection.exec(spec) {
        Ok(proc) => proc,
        Err(error) => return Promise::resolved(Err(error)),
    };
    proc.stdin().end();
    let run = Rc::new(RemoteRun { open: Cell::new(2), on_line: options.on_line, ..Default::default() });
    run.collect(&proc.stdout(), |run| &run.stdout);
    run.collect(&proc.stderr(), |run| &run.stderr);
    if let Some(ms) = options.timeout_ms.filter(|ms| *ms != 0) {
        let (run, proc) = (run.clone(), proc.clone());
        let message = format!("{label} timed out after {} s", num::to_string(num::round(ms as f64 / 1000.0)));
        let message = rt::re!(r"\s+", "g").replace(&message, " ");
        let this = run.clone();
        let timer = set_timeout(ms, move || {
            proc.kill(Some(SIGKILL));
            run.finish(Err(Error::new(message)));
        });
        this.timer.replace(Some(timer.unref()));
    }
    if let Some(signal) = options.signal {
        let (this, proc, reason) = (run.clone(), proc.clone(), signal.clone());
        let id = signal.on_abort(move |_| {
            proc.kill(Some(SIGKILL));
            this.finish(Err(abort_reason(&reason)));
        });
        run.abort.replace(Some((signal, id)));
    }
    let this = run.clone();
    proc.once_error(move |error| this.finish(Err(error.clone())));
    // Resolves once it exited and both streams ended (their last chunks may follow the exit).
    let this = run.clone();
    proc.once_exit(move |code, _| {
        this.exit_code.set(Some(code));
        this.maybe_done();
    });
    run.proc.replace(Some(proc));
    run.done.promise()
}

/// The last `lines` (absent: 3) non-empty lines of command output, for an owner-facing message (no secrets reach it).
pub fn output_tail(text: &str, lines: Option<usize>) -> String {
    let kept: Vec<&str> = text.split('\n').map(str16::trim).filter(|line| !line.is_empty()).collect();
    // `slice(-0)` is `slice(0)`: every line.
    let from = match lines.unwrap_or(3) {
        0 => 0,
        lines => kept.len().saturating_sub(lines),
    };
    str16::slice(&kept[from..].join(" · "), 0, 400).into_owned()
}

/// Why an uploaded archive must not be unpacked, from `bsdtar -tf` (`names`) and `bsdtar -tvf` (`verbose`) of it (bsdtar reads zip,
/// ipa and tarballs alike), or `None` when every entry stays inside the directory it is unpacked into: no absolute path, no `..`
/// segment, no control character in a name; links (symbolic, or a tarball's hard links) only to a relative target that resolves
/// inside, whatever the archive's other links are; nothing below a link; only files, directories and links. Both listings must agree
/// entry by entry (a name with a newline in it does not).
pub fn archive_listing_problem(names: &str, verbose: &str) -> Option<String> {
    let mut entries: Vec<&str> = names.split('\n').collect();
    let mut lines: Vec<&str> = verbose.split('\n').collect();
    for list in [&mut entries, &mut lines] {
        if list.last() == Some(&"") {
            list.pop();
        }
    }
    if entries.is_empty() {
        return Some("it is empty".to_owned());
    }
    if entries.len() != lines.len() {
        return Some("its entry list cannot be read".to_owned());
    }
    let outside = |path: &str| {
        if path.starts_with('/') {
            return true;
        }
        let resolved = posix::normalize(path);
        resolved == ".." || resolved.starts_with("../")
    };
    // Lower case: macOS volumes ignore it.
    let link_key = |path: &str| posix::join(&[path, "."]).trim_end_matches('/').to_lowercase();
    let links: IndexSet<String> = entries.iter().zip(&lines).filter(|(_, line)| line.starts_with('l')).map(|(name, _)| link_key(name)).collect();
    // Whether `path` is, or goes through, a symbolic link of the archive.
    let through_link = |path: &str| {
        let key = link_key(path);
        let parents = key.match_indices('/').map(|(at, _)| &key[..at]);
        parents.chain([key.as_str()]).any(|part| links.contains(part))
    };
    // A `..` after a name: when the name is a link, the file system climbs from where it leads.
    let climbs_from_name = |path: &str| {
        let mut parts = path.split('/').filter(|part| !matches!(*part, "" | ".")).skip_while(|part| *part == "..");
        parts.any(|part| part == "..")
    };
    let quoted = |name: &str| json::quote(&str16::slice(name, 0, 120));
    for (name, line) in entries.into_iter().zip(lines) {
        if name.is_empty() || rt::re!(r"[\u0000-\u001f\u007f]").test(name) {
            return Some("an entry has an unreadable name".to_owned());
        }
        if name.starts_with('/') || name.split('/').any(|part| part == "..") {
            return Some(format!("the entry {} points outside the archive", quoted(name)));
        }
        if through_link(&posix::dirname(name)) {
            return Some(format!("the entry {} is inside a link", quoted(name)));
        }
        let kind = line.chars().next();
        let marker = match kind {
            Some('-' | 'd') => continue,
            Some('l') => format!(" {name} -> "),
            Some('h') => format!(" {name} link to "),
            _ => return Some(format!("the entry {} is not a file, directory or link", quoted(name))),
        };
        let Some((_, target)) = line.split_once(&marker) else { return Some("its entry list cannot be read".to_owned()) };
        // A symbolic link resolves from its own directory; a hard link names an entry of the archive.
        let resolved =
            if kind == Some('l') && !target.starts_with('/') { posix::join(&[&posix::dirname(name), target]) } else { target.to_owned() };
        if target.is_empty() || outside(&resolved) || climbs_from_name(target) || (kind == Some('h') && through_link(target)) {
            return Some(format!("the link {} points outside the archive", quoted(name)));
        }
    }
    None
}

#[cfg(test)]
#[path = "remote_test.rs"]
mod remote_test;
