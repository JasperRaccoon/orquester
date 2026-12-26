//! Port of apps/daemon/src/devices/android/env.ts: the private environment of one appdir's Android tooling (devices spec §5,
//! spikes §2). Every piece (sdkmanager, avdmanager, the emulators, adb, the hub, agent-device) runs with its homes, caches and
//! runtime files under `devicesDir(appDir)` and its own adb server port, so two appdirs on one machine (the live daemon and a dev
//! checkout) never share an adb server, an AVD or a state file. Only an allowlist of the daemon's environment is passed through
//! (no daemon secrets).
use super::emulator::ProcessMarker;
use rt::Env;

/// Every path the local Android host and the toolchain use for one appdir.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidLayout {
    pub devices: String,
    pub tools: String,
    pub sdk: String,
    pub avd: String,
    /// `XDG_RUNTIME_DIR` (0700): emulator discovery files and gRPC tokens.
    pub runtime: String,
    /// `TMPDIR`, npm and Java scratch; and `ANDROID_TMP`: the emulator ignores `TMPDIR` and keeps its disk overlays and crashpad
    /// database (`emu-crash-<version>.db`) in `ANDROID_TMP`, else in `/tmp/android-$USER`.
    pub tmp: String,
    /// `HOME` of the tools: caches that follow `HOME`.
    pub home: String,
    /// `ANDROID_USER_HOME` and `ANDROID_EMULATOR_HOME` (adb keys, emulator prefs).
    pub android_user: String,
    /// `EXPO_DEVICE_HUB_STATE_DIR`: the hub's `server-<port>.json` (token inside, 0600).
    pub hub_state: String,
    pub agent_device_state: String,
    pub agent_device_home: String,
    pub agent_device_claims: String,
    /// The `--config` file pinned to this host's agent-device daemon (0600).
    pub agent_device_config: String,
    /// Per-emulator and hub log files.
    pub logs: String,
    /// Builds streamed in for `install` (`upload_file`).
    pub uploads: String,
    /// `npm_config_cache`.
    pub npm_cache: String,
    /// Downloads kept between installs (cmdline-tools zip, scrcpy-server).
    pub downloads: String,
    /// The host's process record (`hub.json`: hub pid/port, emulator pids).
    pub state_file: String,
}

/// The same layout under one device root (a Linux box host: `/var/lib/orquester/devices` on Blacksmith, where the device caches
/// restore `android-sdk`, `avd` and `tools`; `~/.orquester/devices` on an owner's own machine). `agent_device_config` is not used
/// there: a box host's `--config` file lives on this machine.
pub fn android_layout_at(root: &str) -> AndroidLayout {
    todo!()
}

/// The layout of an appdir on this machine.
pub fn android_layout(app_dir: &str) -> AndroidLayout {
    todo!()
}

/// Private adb server ports: 16000–19999, derived from the appdir (never 5037, the default).
pub const ADB_PORT_BASE: i64 = 16_000;
pub const ADB_PORT_SPAN: i64 = 4_000;

/// The appdir's adb server port.
pub fn adb_server_port(app_dir: &str) -> i64 {
    todo!()
}

/// Variables of the daemon's environment the tools may see.
const PASSTHROUGH: &[&str] = &["PATH", "LANG", "LANGUAGE", "LC_ALL", "LC_CTYPE", "LC_MESSAGES", "TZ", "JAVA_HOME", "SHELL", "TERM"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidEnvOptions {
    /// `USER`/`LOGNAME`.
    pub user: String,
    /// The daemon's node binary: its directory goes first on PATH (the tools' `#!/usr/bin/env node`).
    pub node_path: String,
    /// The private adb server port.
    pub adb_port: i64,
}

/// The environment every Android tool, the hub and agent-device run with.
pub fn build_android_env(layout: &AndroidLayout, base: &Env, options: &AndroidEnvOptions) -> Env {
    todo!()
}

/// The marker a process of this appdir carries in its environment (orphan checks read `/proc/<pid>/environ`).
pub fn appdir_marker(layout: &AndroidLayout) -> ProcessMarker {
    ProcessMarker { key: "ANDROID_AVD_HOME".into(), value: layout.avd.clone() }
}
