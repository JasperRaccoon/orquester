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
use super::download::{DownloadFn, DownloadOptions, PinnedDownload, sha256_file};
use super::lock::with_lock;
use crate::devices::android::exec::{ExecFn, ExecOptions, ExecResult, last_line};
use rt::abort::AbortSignal;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::path::{dirname, join};
use rt::{Env, Error, json};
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
    let (Ok(pkg), Ok(locked)) = (json::parse(&lock.package_json), json::parse(&lock.package_lock)) else { return false };
    pins.iter().all(|(name, version)| {
        json::get_str(&pkg, &["dependencies", name]) == Some(version) && json::get_str(&locked, &["packages", &format!("node_modules/{name}"), "version"]) == Some(version)
    })
}

/// The shipped lock of `name@version`, or `None` when this build ships none for that version.
pub fn tool_lock(name: &str, version: &str) -> Option<ToolLock> {
    let lock = if rt::re!(r"^[a-z0-9-]+$").test(name) { read_lock(name) } else { None };
    lock.filter(|lock| lock_pins(lock, &[(name, version)]))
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
    let dir = tool_dir(root, name, version);
    if !fs::sync::exists(&join(&[&dir, INSTALL_SENTINEL])) || ToolEntry::of(name).is_some_and(|entry| !fs::sync::exists(&join(&[&dir, entry.entry]))) {
        return false;
    }
    name != "expo-device-hub" || fs::sync::exists(&scrcpy_jar_path(&dir))
}

/// Why a program failed: its last output line, else its exit code.
fn failure(result: &ExecResult) -> String {
    Some(last_line(result)).filter(|line| !line.is_empty()).unwrap_or_else(|| format!("exit {}", result.exit_code))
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
    let pinned = SCRCPY_SERVER.download;
    let cached = join(&[downloads, SCRCPY_SERVER.file_name]);
    download(pinned.clone(), cached.clone(), DownloadOptions { signal: signal.clone(), on_progress: None }).await?;
    if sha256_file(&cached).await.is_none_or(|digest| digest != pinned.sha256) {
        return Err(Error::new("The scrcpy-server download does not match its pinned checksum."));
    }
    let target = scrcpy_jar_path(hub_dir);
    fs::mkdir(&dirname(&target), MkdirOptions::RECURSIVE).await?;
    fs::copy_file(&cached, &target, 0).await
}

/// Install `name@version` under `root` unless it is installed; resolves its dir. `on_line` gets npm's output lines.
pub async fn install_npm_tool(root: &str, name: &str, version: &str, deps: &NpmInstallDeps, signal: &AbortSignal, on_line: Option<Rc<dyn Fn(&str)>>) -> rt::Result<String> {
    let dir = tool_dir(root, name, version);
    fs::mkdir(root, MkdirOptions::RECURSIVE.mode(0o700)).await?;
    with_lock(&join(&[root, &format!(".{name}.lock")]), signal, async || {
        if is_tool_installed(root, name, version) {
            return Ok(dir);
        }
        // Installed except the jar (a hub from before pre-seeding, or the jar was removed): repair in place.
        if name == "expo-device-hub" && fs::sync::exists(&join(&[&dir, INSTALL_SENTINEL])) {
            seed_scrcpy_server(&dir, &deps.download, &deps.downloads, signal).await?;
            if is_tool_installed(root, name, version) {
                return Ok(dir);
            }
        }
        let lock = tool_lock(name, version).ok_or_else(|| Error::new(format!("This build ships no lockfile for {name}@{version}.")))?;
        let staging = join(&[root, &format!(".staging-{name}@{version}-{}", &rt::crypto::random_uuid()[..8])]);
        fs::mkdir(&staging, MkdirOptions::RECURSIVE).await?;
        let installed = async {
            fs::write_file(&join(&[&staging, "package.json"]), &lock.package_json).await?;
            fs::write_file(&join(&[&staging, "package-lock.json"]), &lock.package_lock).await?;
            let args = std::iter::once(deps.npm_cli.as_str()).chain(NPM_CI_ARGS.iter().copied()).chain(["--prefix", &staging]).map(String::from).collect();
            let options = ExecOptions {
                env: Some(deps.env.clone()),
                cwd: Some(staging.clone()),
                signal: Some(signal.clone()),
                timeout_ms: Some(15 * 60_000),
                on_line: on_line.clone(),
                ..Default::default()
            };
            let result = (deps.exec)(deps.node_path.clone(), args, options).await?;
            signal.throw_if_aborted()?;
            if result.exit_code != 0 {
                return Err(Error::new(format!("npm could not install {name}@{version}: {}", failure(&result))));
            }
            if let Some(entry) = ToolEntry::of(name).filter(|entry| !fs::sync::exists(&join(&[&staging, entry.entry]))) {
                return Err(Error::new(format!("{name}@{version} installed without {}.", entry.entry)));
            }
            run_native_prebuilds(&staging, &deps.exec, &deps.node_path, &deps.env, signal, on_line.clone()).await?;
            if name == "expo-device-hub" {
                seed_scrcpy_server(&staging, &deps.download, &deps.downloads, signal).await?;
            }
            #[derive(serde::Serialize)]
            #[serde(rename_all = "camelCase")]
            struct Sentinel<'a> {
                name: &'a str,
                version: &'a str,
                installed_at: String,
            }
            let sentinel = Sentinel { name, version, installed_at: rt::date::now_iso() };
            fs::write_file(&join(&[&staging, INSTALL_SENTINEL]), format!("{}\n", json::stringify(&sentinel))).await?;
            fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await?;
            fs::rename(&staging, &dir).await
        }
        .await;
        fs::rm(&staging, RmOptions::RECURSIVE_FORCE).await?;
        installed?;
        let _ = prune_tool_versions(root, name, version).await;
        Ok(dir)
    })
    .await
}

/// The explicit build steps of [`NATIVE_PREBUILDS`] present in `prefix` (best effort: a failure is reported, not thrown).
pub async fn run_native_prebuilds(prefix: &str, exec: &ExecFn, node_path: &str, env: &Env, signal: &AbortSignal, on_line: Option<Rc<dyn Fn(&str)>>) -> rt::Result<()> {
    for (pkg, step) in NATIVE_PREBUILDS {
        let dir = join(&[prefix, pkg]);
        let script = join(&[prefix, step.script]);
        if !fs::sync::exists(&join(&[&dir, "package.json"])) || !fs::sync::exists(&script) {
            continue;
        }
        let args = std::iter::once(script.as_str()).chain(step.args.iter().copied()).map(String::from).collect();
        let options = ExecOptions { env: Some(env.clone()), cwd: Some(dir), signal: Some(signal.clone()), timeout_ms: Some(5 * 60_000), on_line: on_line.clone(), ..Default::default() };
        let result = exec(node_path.to_owned(), args, options).await?;
        if result.exit_code != 0
            && let Some(on_line) = &on_line
        {
            on_line(&format!(
                "warning: the prebuilt binary of {} was not installed ({}); the hub fetches it when WebRTC is first used.",
                pkg.replacen("node_modules/", "", 1),
                failure(&result)
            ));
        }
    }
    Ok(())
}

/// Remove every `<name>@*` except `current` and the most recently installed other one; staging leftovers go too. The entry names
/// removed.
pub async fn prune_tool_versions(root: &str, name: &str, current: &str) -> rt::Result<Vec<String>> {
    let entries = fs::readdir(root).await.unwrap_or_default();
    let prefix = format!("{name}@");
    let mut others: Vec<(String, f64)> = Vec::new();
    let mut removed = Vec::new();
    for entry in entries {
        if entry.starts_with(&format!(".staging-{prefix}")) {
            fs::rm(&join(&[root, &entry]), RmOptions::RECURSIVE_FORCE).await?;
            removed.push(entry);
            continue;
        }
        if !entry.starts_with(&prefix) || entry == format!("{prefix}{current}") {
            continue;
        }
        let installed_at = fs::stat(&join(&[root, &entry, INSTALL_SENTINEL])).await.map_or(0.0, |sentinel| sentinel.mtime_ms());
        others.push((entry, installed_at));
    }
    rt::sort::sort_by_num(&mut others, |a, b| b.1 - a.1);
    let keep = others.iter().position(|(_, installed_at)| *installed_at > 0.0);
    for (at, (entry, _)) in others.into_iter().enumerate() {
        if Some(at) == keep {
            continue;
        }
        fs::rm(&join(&[root, &entry]), RmOptions::RECURSIVE_FORCE).await?;
        removed.push(entry);
    }
    Ok(removed)
}

/// npm's CLI next to the daemon's node (`<prefix>/lib/node_modules/npm/bin/npm-cli.js`).
pub fn find_npm_cli(node_path: &str) -> Option<String> {
    let bin = dirname(node_path);
    let prefix = dirname(&bin);
    [join(&[&prefix, "lib", "node_modules", "npm", "bin", "npm-cli.js"]), join(&[&bin, "node_modules", "npm", "bin", "npm-cli.js"])].into_iter().find(|candidate| fs::sync::exists(candidate))
}

#[cfg(test)]
#[path = "npm_tools_test.rs"]
mod npm_tools_test;
