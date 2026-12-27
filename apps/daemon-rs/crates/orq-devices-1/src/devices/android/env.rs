//! Port of apps/daemon/src/devices/android/env.ts: the private environment of one appdir's Android tooling (devices spec §5,
//! spikes §2). Every piece (sdkmanager, avdmanager, the emulators, adb, the hub, agent-device) runs with its homes, caches and
//! runtime files under `devicesDir(appDir)` and its own adb server port, so two appdirs on one machine (the live daemon and a dev
//! checkout) never share an adb server, an AVD or a state file. Only an allowlist of the daemon's environment is passed through
//! (no daemon secrets).
use super::emulator::ProcessMarker;
use orq_config_3::config_pkg::{android_avd_dir, android_sdk_dir, devices_dir, devices_hub_state_path, devices_runtime_dir, devices_tools_dir};
use rt::path::{dirname, join};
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
    let agent_device = join(&[root, "agent-device"]);
    AndroidLayout {
        devices: root.to_owned(),
        tools: join(&[root, "tools"]),
        sdk: join(&[root, "android-sdk"]),
        avd: join(&[root, "avd"]),
        runtime: join(&[root, "runtime"]),
        tmp: join(&[root, "tmp"]),
        home: join(&[root, "home"]),
        android_user: join(&[root, "android-user"]),
        hub_state: join(&[root, "hub-state"]),
        agent_device_state: join(&[&agent_device, "state"]),
        agent_device_home: join(&[&agent_device, "home"]),
        agent_device_claims: join(&[&agent_device, "claims"]),
        agent_device_config: join(&[&agent_device, "config.json"]),
        logs: join(&[root, "logs"]),
        uploads: join(&[root, "uploads"]),
        npm_cache: join(&[root, "cache", "npm"]),
        downloads: join(&[root, "cache", "downloads"]),
        state_file: join(&[root, "android-host.json"]),
    }
}

/// The layout of an appdir on this machine.
pub fn android_layout(app_dir: &str) -> AndroidLayout {
    AndroidLayout {
        tools: devices_tools_dir(app_dir),
        sdk: android_sdk_dir(app_dir),
        avd: android_avd_dir(app_dir),
        runtime: devices_runtime_dir(app_dir),
        state_file: devices_hub_state_path(app_dir),
        ..android_layout_at(&devices_dir(app_dir))
    }
}

/// Private adb server ports: 16000–19999, derived from the appdir (never 5037, the default).
pub const ADB_PORT_BASE: i64 = 16_000;
pub const ADB_PORT_SPAN: i64 = 4_000;

/// The appdir's adb server port.
pub fn adb_server_port(app_dir: &str) -> i64 {
    let digest = rt::crypto::sha256().update(app_dir).digest();
    let first = digest.iter().take(4).fold(0_i64, |n, byte| n << 8 | i64::from(*byte));
    ADB_PORT_BASE + first % ADB_PORT_SPAN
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
    let mut env = Env::new();
    for key in PASSTHROUGH {
        if let Some(value) = base.get(*key) {
            env.insert((*key).to_owned(), value.clone());
        }
    }
    let base_path = base.get("PATH").map_or("/usr/local/bin:/usr/bin:/bin", String::as_str);
    let path = [
        dirname(&options.node_path),
        join(&[&layout.sdk, "platform-tools"]),
        join(&[&layout.sdk, "emulator"]),
        join(&[&layout.sdk, "cmdline-tools", "latest", "bin"]),
        base_path.to_owned(),
    ]
    .join(":");
    env.insert("PATH".to_owned(), path);
    let adb_port = options.adb_port.to_string();
    let set: &[(&str, &str)] = &[
        ("USER", &options.user),
        ("LOGNAME", &options.user),
        ("HOME", &layout.home),
        ("TMPDIR", &layout.tmp),
        ("ANDROID_TMP", &layout.tmp),
        ("XDG_RUNTIME_DIR", &layout.runtime),
        ("XDG_CACHE_HOME", &join(&[&layout.home, ".cache"])),
        ("XDG_CONFIG_HOME", &join(&[&layout.home, ".config"])),
        ("XDG_DATA_HOME", &join(&[&layout.home, ".local", "share"])),
        ("ANDROID_HOME", &layout.sdk),
        ("ANDROID_SDK_ROOT", &layout.sdk),
        ("ANDROID_USER_HOME", &layout.android_user),
        ("ANDROID_EMULATOR_HOME", &layout.android_user),
        ("ANDROID_AVD_HOME", &layout.avd),
        ("ANDROID_ADB_SERVER_PORT", &adb_port),
        ("EXPO_DEVICE_HUB_STATE_DIR", &layout.hub_state),
        // The hub never launches emulators here (--hide-boot-device); should it ever, same flags.
        ("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS", "-gpu swangle_indirect -no-snapshot-save -no-metrics -camera-back none -camera-front none"),
        ("AGENT_DEVICE_STATE_DIR", &layout.agent_device_state),
        ("AGENT_DEVICE_HOME", &layout.agent_device_home),
        ("AGENT_DEVICE_CLAIMS_DIR", &layout.agent_device_claims),
        ("AGENT_DEVICE_DAEMON_IDLE_TIMEOUT_MS", "0"),
        ("AGENT_DEVICE_DAEMON_SERVER_MODE", "http"),
        ("AGENT_DEVICE_NO_UPDATE_NOTIFIER", "1"),
        ("npm_config_cache", &layout.npm_cache),
        ("npm_config_update_notifier", "false"),
        ("npm_config_fund", "false"),
        ("npm_config_audit", "false"),
        ("NO_UPDATE_NOTIFIER", "1"),
        ("NO_COLOR", "1"),
        ("FORCE_COLOR", "0"),
    ];
    for (key, value) in set {
        env.insert((*key).to_owned(), (*value).to_owned());
    }
    env
}

/// The marker a process of this appdir carries in its environment (orphan checks read `/proc/<pid>/environ`).
pub fn appdir_marker(layout: &AndroidLayout) -> ProcessMarker {
    ProcessMarker { key: "ANDROID_AVD_HOME".into(), value: layout.avd.clone() }
}

#[cfg(test)]
#[path = "env_test.rs"]
mod env_test;
