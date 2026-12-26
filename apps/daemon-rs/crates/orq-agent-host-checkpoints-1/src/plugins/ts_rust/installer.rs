//! Port of apps/daemon/src/plugins/ts-rust/installer.ts
//!
//! Verified install of one release of a TypeScript 7 engine, tsc-rs (pingdotgg/ts-rust) or tsrs (oxc-project/tsrs), from the npm registry
//! (spec §4.1–4.2): every network access goes through injected deps so the tests install local fixture tarballs. A [`TsCheckerEngineSpec`]
//! names what differs.
//!
//! Layout under an engine's dir (`<appdir>/daemon/plugins/ts-rust/` for tsc-rs, its `tsrs/` subdir for tsrs):
//!
//! ```text
//! versions/<version>/   tsc-rs: the platform package's whole `lib/` dir: the native `tsc` (`tsc.exe` on win32) needs the lib .d.ts files
//!                       shipped beside it; tsrs: the whole package, its `tsrs` binary beside the lib .d.ts files it reads
//! .tmp/                 download and extract staging; emptied on start
//! ```
//!
//! A release is downloaded into `.tmp/`, its sha512 checked against the registry's `dist.integrity` before anything is extracted,
//! smoke-tested, and only then renamed into `versions/<version>`. Any failure removes the staging dir and leaves `versions/` as it was. Which
//! version is current is the plugins service's business (plugins.json); this module never reads or writes it.
use orq_api_5::api_pkg::TsCheckerEngine;
use orq_config_3::config_pkg::PluginInstalledVersion;
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::fetch::FetchFn;
use rt::{Env, ErrorClass, LocalBoxFuture, Result, path};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::ops::{Index, IndexMut};
use std::rc::Rc;

pub const NPM_REGISTRY: &str = "https://registry.npmjs.org";
const REGISTRY_TIMEOUT_MS: i64 = 30_000;
/// The platform tarballs are ~15–50 MB; a stalled download must not hold the job queue forever.
const DOWNLOAD_TIMEOUT_MS: i64 = 10 * 60_000;
const EXTRACT_TIMEOUT_MS: i64 = 2 * 60_000;
pub const SMOKE_TEST_TIMEOUT_MS: i64 = 30_000;

rt::string_enum! {
    /// Which install step failed; recorded as `last_error.step`.
    pub enum TsRustInstallStep {
        Registry = "registry",
        Download = "download",
        Integrity = "integrity",
        Extract = "extract",
        SmokeTest = "smoke-test",
        Install = "install",
    }
}

/// An install step that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TsRustInstallError {
    pub step: TsRustInstallStep,
    pub message: String,
}
impl TsRustInstallError {
    /// `new TsRustInstallError(step, message)`.
    pub fn new(step: TsRustInstallStep, message: impl Into<String>) -> Self {
        Self { step, message: message.into() }
    }
}
impl ErrorClass for TsRustInstallError {
    fn name(&self) -> Cow<'static, str> {
        "TsRustInstallError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("step".to_owned(), self.step.as_str().into())])
    }
}

/// A release resolved from the registry: what [`install_ts_rust_release`] downloads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TsRustRelease {
    pub version: String,
    /// The platform package's `dist.tarball`.
    pub tarball: String,
    /// The platform package's `dist.integrity` (SRI, sha512).
    pub integrity: String,
}

/// How a smoke test ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SmokeTestResult {
    /// The exit code, or `None` when killed by a signal or never started.
    pub exit_code: Option<i64>,
    pub stdout: String,
    pub timed_out: bool,
    /// The spawn error code (ENOENT, EACCES, …) when the binary did not start.
    pub spawn_error: Option<String>,
}

/// How to run a smoke test.
#[derive(Clone, Debug)]
pub struct SmokeTestOptions {
    pub cwd: String,
    pub env: Env,
    pub timeout_ms: i64,
    pub signal: AbortSignal,
}

/// [`TsRustInstallerDeps::fetch_json`]; alone it is TS's `Pick<TsRustInstallerDeps, "fetchJson">`.
pub type FetchJson = Rc<dyn Fn(String, AbortSignal) -> LocalBoxFuture<'static, Result<Value>>>;
/// [`TsRustInstallerDeps::fetch_tarball`].
pub type FetchTarball = Rc<dyn Fn(String, String, AbortSignal) -> LocalBoxFuture<'static, Result<()>>>;
/// [`TsRustInstallerDeps::run_smoke_test`].
pub type RunSmokeTest = Rc<dyn Fn(String, SmokeTestOptions) -> LocalBoxFuture<'static, Result<SmokeTestResult>>>;

/// The installer's network, smoke-test runner and clock.
#[derive(Clone)]
pub struct TsRustInstallerDeps {
    /// `(url, signal)`.
    pub fetch_json: FetchJson,
    /// `(url, dest, signal)`: stream `url` into the file `dest`.
    pub fetch_tarball: FetchTarball,
    /// `(binary, options)`: run `<binary> --version` with exactly `env`, killed after `timeout_ms` or on `signal`.
    pub run_smoke_test: RunSmokeTest,
    pub now: Rc<dyn Fn() -> Date>,
}

rt::string_enum! {
    /// The C library of a Linux host, which picks tsrs's platform package.
    pub enum HostLibc { Glibc = "glibc", Musl = "musl" }
}

/// TS `Record<TsCheckerEngine, T>`: `record[engine]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerEngine<T> {
    pub tsrs: T,
    #[serde(rename = "tsc-rs")]
    pub tsc_rs: T,
}
impl<T> Index<TsCheckerEngine> for PerEngine<T> {
    type Output = T;
    fn index(&self, engine: TsCheckerEngine) -> &T {
        match engine {
            TsCheckerEngine::Tsrs => &self.tsrs,
            TsCheckerEngine::TscRs => &self.tsc_rs,
        }
    }
}
impl<T> IndexMut<TsCheckerEngine> for PerEngine<T> {
    fn index_mut(&mut self, engine: TsCheckerEngine) -> &mut T {
        match engine {
            TsCheckerEngine::Tsrs => &mut self.tsrs,
            TsCheckerEngine::TscRs => &mut self.tsc_rs,
        }
    }
}

/// What differs between the engines' npm packages: one of [`TS_CHECKER_ENGINE_SPECS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TsCheckerEngineSpec {
    pub id: TsCheckerEngine,
    /// The npm package whose `latest` names the release.
    pub main_package: &'static str,
    /// The dir of the platform tarball installed as `versions/<version>/` (holds the binary): `package` or `package/lib`.
    pub package_dir: &'static str,
}
impl TsCheckerEngineSpec {
    /// The platform package with the native binary for this host, or `None` where the engine ships no build. `platform` and `arch` are
    /// Node's names.
    pub fn platform_package(&self, platform: &str, arch: &str, libc: HostLibc) -> Option<String> {
        if !matches!(arch, "x64" | "arm64") {
            return None;
        }
        match (self.id, platform) {
            (TsCheckerEngine::TscRs, "linux" | "darwin" | "win32") => Some(format!("@tsc-rs/{platform}-{arch}")),
            // tsrs ships Linux (glibc and musl) on x64 and arm64, and Apple Silicon macOS; no Windows, no Intel Mac.
            (TsCheckerEngine::Tsrs, "darwin") if arch == "arm64" => Some("@tsrs/darwin-arm64".to_owned()),
            (TsCheckerEngine::Tsrs, "linux") => Some(format!("@tsrs/linux-{arch}-{}", if libc == HostLibc::Musl { "musl" } else { "gnu" })),
            _ => None,
        }
    }
    /// The binary's file name on `platform`.
    pub fn binary_name(&self, platform: &str) -> &'static str {
        match (self.id, platform == "win32") {
            (TsCheckerEngine::TscRs, true) => "tsc.exe",
            (TsCheckerEngine::TscRs, false) => "tsc",
            (TsCheckerEngine::Tsrs, true) => "tsrs.exe",
            (TsCheckerEngine::Tsrs, false) => "tsrs",
        }
    }
}

pub static TSC_RS_ENGINE: TsCheckerEngineSpec = TsCheckerEngineSpec { id: TsCheckerEngine::TscRs, main_package: "tsc-rs", package_dir: "package/lib" };
pub static TSRS_ENGINE: TsCheckerEngineSpec = TsCheckerEngineSpec { id: TsCheckerEngine::Tsrs, main_package: "tsrs", package_dir: "package" };
/// Each engine's spec: `TS_CHECKER_ENGINE_SPECS[engine]`.
pub static TS_CHECKER_ENGINE_SPECS: PerEngine<&'static TsCheckerEngineSpec> = PerEngine { tsrs: &TSRS_ENGINE, tsc_rs: &TSC_RS_ENGINE };

/// glibc when this host runs on one, else musl. TS asks Node's report for its own runtime; here it is the host's C library.
pub fn detect_host_libc() -> HostLibc {
    todo!()
}

/// `<engine dir>/versions`.
pub fn ts_rust_versions_dir(engine_dir: &str) -> String {
    path::join(&[engine_dir, "versions"])
}

/// An installed version's binary. `platform` defaults to this host's.
pub fn ts_rust_binary_path(engine: &TsCheckerEngineSpec, engine_dir: &str, version: &str, platform: Option<&str>) -> String {
    let binary = engine.binary_name(platform.unwrap_or_else(|| rt::process::platform()));
    path::join(&[&ts_rust_versions_dir(engine_dir), version, binary])
}

/// `<engine dir>/.tmp`.
pub fn ts_rust_staging_dir(engine_dir: &str) -> String {
    path::join(&[engine_dir, ".tmp"])
}

/// The env the smoke test runs with: the daemon's own, minus every `ORQUESTER_*` key (the appdir, the HTTP password and the like are none of
/// the engine's business).
pub fn smoke_test_env(env: &Env) -> Env {
    env.iter().filter(|(key, _)| !key.starts_with("ORQUESTER_")).map(|(key, value)| (key.clone(), value.clone())).collect()
}

/// Ask the registry for the platform package's tarball of `pinned`, or by default of the engine's latest release (`<main_package>/latest`).
/// Fails with a [`TsRustInstallError`] at `registry`.
pub async fn resolve_ts_rust_release(
    engine: &TsCheckerEngineSpec,
    platform_package: &str,
    fetch_json: &FetchJson,
    signal: AbortSignal,
    pinned: Option<&str>,
) -> Result<TsRustRelease> {
    todo!()
}

/// Options of [`install_ts_rust_release`].
#[derive(Clone, Debug, Default)]
pub struct InstallTsRustOptions {
    /// Default: this host's.
    pub platform: Option<String>,
    /// The daemon's env; the smoke test gets it minus `ORQUESTER_*` keys.
    pub env: Env,
    pub signal: AbortSignal,
    /// Default [`SMOKE_TEST_TIMEOUT_MS`].
    pub smoke_test_timeout_ms: Option<i64>,
}

/// Download, verify, extract and smoke-test `release`, then rename it into `versions/<version>`. A leftover dir of the same version (an older
/// install the state no longer names) is replaced. Answers the record to store as `current`; fails with a [`TsRustInstallError`] naming the
/// failed step.
///
/// The staging dir is removed at the end, so the caller must not drop this future half way: run it inside `rt::spawn`.
pub async fn install_ts_rust_release(
    engine: &TsCheckerEngineSpec,
    engine_dir: &str,
    release: &TsRustRelease,
    deps: &TsRustInstallerDeps,
    options: InstallTsRustOptions,
) -> Result<PluginInstalledVersion> {
    todo!()
}

/// Delete every `versions/*` dir of the engine not named in `keep`.
pub async fn prune_ts_rust_versions(engine_dir: &str, keep: &[String]) -> Result<()> {
    todo!()
}

/// Delete the engine's `versions/` entirely ("Remove downloads").
pub async fn remove_ts_rust_versions(engine_dir: &str) -> Result<()> {
    todo!()
}

/// Empty the engine's staging dir: whatever is in it was left by a daemon that stopped mid-install.
pub async fn clear_ts_rust_staging(engine_dir: &str) -> Result<()> {
    todo!()
}

/// Registry access over `fetch_impl` (default: the global fetch), with the real smoke-test runner and clock. The box tooling provisioner
/// takes an injected fetch through this.
pub fn ts_rust_installer_deps_with_fetch(fetch_impl: Option<FetchFn>) -> TsRustInstallerDeps {
    todo!()
}

/// Real registry access over the global fetch. Used by the daemon, never by the tests.
pub fn default_ts_rust_installer_deps() -> TsRustInstallerDeps {
    ts_rust_installer_deps_with_fetch(None)
}

/// `<binary> --version`: no shell, exactly the given env, SIGKILL on timeout.
pub async fn run_version_command(binary: &str, options: SmokeTestOptions) -> SmokeTestResult {
    todo!()
}

/// The base64 sha512 digests an SRI string names (other algorithms are ignored).
pub fn sha512_digests(integrity: &str) -> Vec<String> {
    todo!()
}

/// The base64 sha512 of a file's bytes, as an SRI digest names it.
pub async fn sha512_base64(file: &str) -> Result<String> {
    todo!()
}
