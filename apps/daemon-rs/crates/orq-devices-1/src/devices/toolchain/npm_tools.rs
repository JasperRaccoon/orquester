//! Port of apps/daemon/src/devices/toolchain/npm-tools.ts: pinned npm tools under `devicesToolsDir` (devices spec §5).
//! `<root>/<name>@<version>` is an npm prefix holding exactly that version. An install goes to a staging dir with the daemon's
//! own Node and npm: the tool's shipped lockfile (`locks/<name>/`, every transitive dependency pinned with its integrity hash) is
//! installed with `npm ci --ignore-scripts` (no package lifecycle script runs), then the explicit build steps
//! ([`NATIVE_PREBUILDS`]) and the post-install step (the hub's scrcpy-server jar) run, the `.install-complete` sentinel is
//! written, and the dir is renamed into place; a dir without the sentinel is not installed. One lock per tool; versions other
//! than the current and the previous one are pruned. Box hosts install both tools from `locks/box-tools/` the same way
//! ([`BOX_TOOLS_LOCK`]).
//!
//! Regenerate a lock after a version bump (`tool-versions.json`): in an empty dir with the package.json below,
//! `npm install --package-lock-only --ignore-scripts`.
use super::download::{DownloadFn, PinnedDownload};
use crate::devices::android::exec::ExecFn;
use rt::Env;
use rt::abort::AbortSignal;
use std::borrow::Cow;
use std::rc::Rc;
use std::sync::LazyLock;

pub const INSTALL_SENTINEL: &str = ".install-complete";

/// [`SCRCPY_SERVER`]'s type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrcpyServer {
    pub version: &'static str,
    pub file_name: &'static str,
    /// Its `url`, `sha256` and `size`.
    pub download: PinnedDownload,
}

/// serve-emu (inside expo-device-hub) fetches this from GitHub on the first stream; it is pre-seeded at install so streaming
/// never downloads. SHA-256 computed from the official v4.0 release asset.
pub const SCRCPY_SERVER: ScrcpyServer = ScrcpyServer {
    version: "4.0",
    file_name: "scrcpy-server-v4.0",
    download: PinnedDownload {
        url: Cow::Borrowed("https://github.com/Genymobile/scrcpy/releases/download/v4.0/scrcpy-server-v4.0"),
        sha256: Cow::Borrowed("84924bd564a1eb6089c872c7521f968058977f91f5ff02514a8c74aff3210f3a"),
        size: Some(732_226),
    },
};

/// A tool's files inside its npm prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolEntry {
    /// The package's entry module, run with the daemon's node.
    pub entry: &'static str,
    /// Its `.bin` link.
    pub bin: &'static str,
}
impl ToolEntry {
    /// `TOOL_ENTRY[name]`.
    pub fn of(name: &str) -> Option<&'static ToolEntry> {
        TOOL_ENTRY.iter().find(|(tool, _)| *tool == name).map(|(_, entry)| entry)
    }
}

/// The tools' entries, by package name.
pub static TOOL_ENTRY: &[(&str, ToolEntry)] = &[
    ("expo-device-hub", ToolEntry { entry: "node_modules/expo-device-hub/dist/server/cli.mjs", bin: "node_modules/.bin/expo-device-hub" }),
    ("agent-device", ToolEntry { entry: "node_modules/agent-device/bin/agent-device.mjs", bin: "node_modules/.bin/agent-device" }),
];

/// A shipped `package.json` + `package-lock.json` pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolLock {
    pub package_json: String,
    pub package_lock: String,
}

fn read_lock(dir: &str) -> Option<ToolLock> {
    let read = |file: &str| rt::assets::read_to_string(&format!("devices/toolchain/locks/{dir}/{file}")).ok();
    Some(ToolLock { package_json: read("package.json")?, package_lock: read("package-lock.json")? })
}

/// Whether a lock pins exactly these top-level `(name, version)`s.
pub fn lock_pins(lock: &ToolLock, pins: &[(&str, &str)]) -> bool {
    todo!()
}

/// The shipped lock of `name@version`, or `None` when this build ships none for that version.
pub fn tool_lock(name: &str, version: &str) -> Option<ToolLock> {
    todo!()
}

/// Both pinned tools in one npm prefix (a box's tools dir: what the device-tools cache holds).
pub static BOX_TOOLS_LOCK: LazyLock<Option<ToolLock>> = LazyLock::new(|| read_lock("box-tools"));

/// A command of [`NATIVE_PREBUILDS`]: a script run with node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativePrebuild {
    pub script: &'static str,
    pub args: &'static [&'static str],
}

/// Native builds lifecycle scripts would have run, run explicitly after `npm ci --ignore-scripts`: package dir → the command in
/// it. node-datachannel (the hub's WebRTC publisher only, loaded lazily) fetches its prebuilt N-API binary; a failure only leaves
/// WebRTC to the hub's own repair.
pub static NATIVE_PREBUILDS: &[(&str, NativePrebuild)] =
    &[("node_modules/node-datachannel", NativePrebuild { script: "node_modules/prebuild-install/bin.js", args: &["-r", "napi"] })];

/// `npm ci` flags of every pinned install: the lockfile only, no lifecycle scripts.
pub const NPM_CI_ARGS: &[&str] = &["ci", "--ignore-scripts", "--no-audit", "--no-fund", "--loglevel=error"];

/// POSIX shell run in an npm prefix holding a shipped `package.json` + `package-lock.json` (a box's tools dir):
/// `npm ci --ignore-scripts`, then [`NATIVE_PREBUILDS`] (best effort). Constant text.
pub static NPM_CI_SCRIPT: LazyLock<String> = LazyLock::new(|| {
    let steps: Vec<String> = NATIVE_PREBUILDS
        .iter()
        .map(|(pkg, step)| {
            let (script, args, name) = (step.script, step.args.join(" "), pkg.replacen("node_modules/", "", 1));
            format!(
                "if [ -f '{pkg}/package.json' ] && [ -f '{script}' ]; then\n  (cd '{pkg}' && node \"$prefix/{script}\" {args}) || echo \"warning: the prebuilt binary of {name} was not installed\" >&2\nfi"
            )
        })
        .collect();
    format!("npm {}\nprefix=$(pwd)\n{}\n", NPM_CI_ARGS.join(" "), steps.join("\n"))
});

/// `<root>/<name>@<version>`.
pub fn tool_dir(root: &str, name: &str, version: &str) -> String {
    rt::path::join(&[root, &format!("{name}@{version}")])
}

/// Where serve-emu looks for the jar inside a hub install.
pub fn scrcpy_jar_path(hub_dir: &str) -> String {
    rt::path::join(&[hub_dir, "node_modules", "expo-device-hub", "vendor", "serve-emu", "vendor", SCRCPY_SERVER.file_name])
}

/// Installed: the sentinel and the entry module exist (and the hub has its jar).
pub fn is_tool_installed(root: &str, name: &str, version: &str) -> bool {
    todo!()
}

/// What an install needs. The functions that use a part of it in TS (`Pick<NpmInstallDeps, …>`) take it whole or by field.
#[derive(Clone)]
pub struct NpmInstallDeps {
    pub exec: ExecFn,
    pub download: DownloadFn,
    /// The daemon's node.
    pub node_path: String,
    /// npm's CLI script (`…/npm/bin/npm-cli.js`).
    pub npm_cli: String,
    pub env: Env,
    /// Kept downloads (the scrcpy jar).
    pub downloads: String,
}

/// Copy the verified scrcpy-server jar into a hub install (downloaded once into `downloads`).
pub async fn seed_scrcpy_server(hub_dir: &str, download: &DownloadFn, downloads: &str, signal: &AbortSignal) -> rt::Result<()> {
    todo!()
}

/// Install `name@version` under `root` unless it is installed; resolves its dir. `on_line` gets npm's output lines.
pub async fn install_npm_tool(root: &str, name: &str, version: &str, deps: &NpmInstallDeps, signal: &AbortSignal, on_line: Option<Rc<dyn Fn(&str)>>) -> rt::Result<String> {
    todo!()
}

/// The explicit build steps of [`NATIVE_PREBUILDS`] present in `prefix` (best effort: a failure is reported, not thrown).
pub async fn run_native_prebuilds(prefix: &str, exec: &ExecFn, node_path: &str, env: &Env, signal: &AbortSignal, on_line: Option<Rc<dyn Fn(&str)>>) -> rt::Result<()> {
    todo!()
}

/// Remove every `<name>@*` except `current` and the most recently installed other one; staging leftovers go too. The entry names
/// removed.
pub async fn prune_tool_versions(root: &str, name: &str, current: &str) -> rt::Result<Vec<String>> {
    todo!()
}

/// npm's CLI next to the daemon's node (`<prefix>/lib/node_modules/npm/bin/npm-cli.js`).
pub fn find_npm_cli(node_path: &str) -> Option<String> {
    todo!()
}
