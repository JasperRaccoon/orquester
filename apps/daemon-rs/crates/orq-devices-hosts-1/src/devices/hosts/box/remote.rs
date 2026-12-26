//! Port of apps/daemon/src/devices/hosts/box/remote.ts: what a box device host runs in its box, over `BoxConnection` (never SSH,
//! never a shell around a secret). Where the device state lives, the probe, the pinned-tool install, the hub's and the agent-device
//! daemon's start commands, and a bounded `exec` helper.
//!
//! Secrets: the hub's session token and the agent-device daemon's token are generated in the box (expo-device-hub's
//! `--require-token` mints its own; agent-device writes `daemon.json`, 0600) and read back over the box link into daemon memory.
//! Neither ever appears in a process argument, an env var the daemon sets, or a log line; the hub's stdout (its startup link carries
//! the token) goes to /dev/null.
use orq_api_5::api_pkg::DevicePlatform;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxExecOptions};
use orq_boxes_github_1::boxes::github::device_cache::{BOX_DEVICES_DIR, DEVICE_TOOL_VERSIONS};
use orq_devices_1::devices::toolchain::npm_tools::NPM_CI_SCRIPT;
use rt::abort::AbortSignal;
use rt::path::posix;
use rt::{Env, Promise};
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

/// Reads [`PROBE_SCRIPT`]'s output.
pub fn parse_probe(stdout: &str) -> RemoteProbe {
    todo!()
}

/// The env every device command in the box runs with: the probed PATH with Node's dir first.
pub fn remote_env(probe: &RemoteProbe) -> Env {
    todo!()
}

// Tools

/// `<name>@<version>` of every pinned tool.
pub static DEVICE_TOOL_PACKAGES: LazyLock<Vec<String>> =
    LazyLock::new(|| DEVICE_TOOL_VERSIONS.iter().map(|(name, version)| format!("{name}@{version}")).collect());

/// Install the pinned tools into `$TOOLS` the way the cache-warming workflow does (`DEVICE_TOOLS_STEP_SCRIPT`), so a restored cache
/// and an install look the same: from the shipped lockfile [`write_box_tool_locks`] put there, `npm ci --ignore-scripts` (no
/// lifecycle script runs), then the explicit native prebuilds. `$TOOLS` comes from the env; the rest is constant.
pub static INSTALL_TOOLS_SCRIPT: LazyLock<String> = LazyLock::new(|| format!("set -eu\ncd \"$TOOLS\"\n{}", *NPM_CI_SCRIPT));

/// Put the shipped `package.json` + `package-lock.json` of both tools into the box's tools dir (before [`INSTALL_TOOLS_SCRIPT`]).
pub async fn write_box_tool_locks(link: &dyn BoxConnection, tools: &str) -> rt::Result<()> {
    todo!()
}

/// The installed version of a tool from its `package.json` text.
pub fn installed_tool_version(package_json: Option<&str>) -> Option<String> {
    todo!()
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
    todo!()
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
    todo!()
}

/// The env of every agent-device command in the box: our daemon's state dir, HTTP server, no idle exit.
pub fn agent_device_env(layout: &RemoteLayout, env: &Env) -> Env {
    todo!()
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
    todo!()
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

/// Run a command in the box to completion (never through a shell unless the caller passes `/bin/sh -c` with constant text). It
/// starts now, before the answer is awaited. The exit code is -1 when it was killed; rejects when it could not start, timed out or
/// was aborted (with the signal's reason). `spec`'s own `signal` and `pty` stay unset.
pub fn exec_remote(connection: &dyn BoxConnection, spec: BoxExecOptions, options: ExecRemoteOptions) -> Promise<rt::Result<RemoteResult>> {
    todo!()
}

/// The last `lines` (absent: 3) non-empty lines of command output, for an owner-facing message (no secrets reach it).
pub fn output_tail(text: &str, lines: Option<usize>) -> String {
    todo!()
}

/// Why an uploaded archive must not be unpacked, from `bsdtar -tf` (`names`) and `bsdtar -tvf` (`verbose`) of it (bsdtar reads zip,
/// ipa and tarballs alike), or `None` when every entry stays inside the directory it is unpacked into: no absolute path, no `..`
/// segment, no control character in a name; links (symbolic, or a tarball's hard links) only to a relative target that resolves
/// inside; only files, directories and links. Both listings must agree entry by entry (a name with a newline in it does not).
pub fn archive_listing_problem(names: &str, verbose: &str) -> Option<String> {
    todo!()
}
