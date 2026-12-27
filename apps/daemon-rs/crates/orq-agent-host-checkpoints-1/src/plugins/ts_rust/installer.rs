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
use rt::fetch::{FetchFn, RequestInit, global_fetch};
use rt::fs::{self, MkdirOptions, ReadStreamOptions, RmOptions, WriteStreamOptions, create_read_stream, create_write_stream};
use rt::process::{ExecException, ExecFileOptions, SIGKILL, exec_file};
use rt::stream::{PipelineOptions, pipeline_with};
use rt::{Env, Error, ErrorClass, LocalBoxFuture, Regex, Result, crypto, num, path, str16, uri};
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
    // A build linked to glibc runs on one; a static build asks for glibc's loader.
    let glibc = || {
        cfg!(target_env = "gnu") || ["/lib64/ld-linux-x86-64.so.2", "/lib/ld-linux-aarch64.so.1"].iter().any(|loader| fs::sync::exists(loader))
    };
    if rt::process::platform() == "linux" && glibc() { HostLibc::Glibc } else { HostLibc::Musl }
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

/// The version becomes a directory name under versions/: a plain semver only.
fn version_pattern() -> &'static Regex {
    rt::re!(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$")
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
    step(TsRustInstallStep::Registry, REGISTRY_TIMEOUT_MS, &signal, async |bounded: AbortSignal| {
        let version = match pinned {
            Some(pinned) => Some(pinned.to_owned()),
            None => {
                let latest = fetch_json(format!("{NPM_REGISTRY}/{}/latest", engine.main_package), bounded.clone()).await?;
                field(Some(&latest), "version").and_then(Value::as_str).map(str::to_owned)
            }
        };
        let Some(version) = version.filter(|version| version_pattern().test(version)) else {
            return Err(Error::new(format!("the registry returned no valid {} version", engine.main_package)));
        };
        let name = platform_package.replacen('/', "%2f", 1);
        let meta = fetch_json(format!("{NPM_REGISTRY}/{name}/{}", uri::encode_uri_component(&version)), bounded).await?;
        if field(Some(&meta), "version").and_then(Value::as_str) != Some(&version) {
            return Err(Error::new(format!("the registry has no {platform_package}@{version}")));
        }
        let dist = field(Some(&meta), "dist");
        let tarball = field(dist, "tarball").and_then(Value::as_str);
        let integrity = field(dist, "integrity").and_then(Value::as_str);
        let Some(tarball) = tarball.filter(|tarball| tarball.starts_with("https://")) else {
            return Err(Error::new(format!("{platform_package}@{version} has no https tarball")));
        };
        let Some(integrity) = integrity.filter(|integrity| !sha512_digests(integrity).is_empty()) else {
            return Err(Error::new(format!("{platform_package}@{version} has no sha512 integrity")));
        };
        Ok(TsRustRelease { version, tarball: tarball.to_owned(), integrity: integrity.to_owned() })
    })
    .await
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
    if !version_pattern().test(&release.version) {
        return Err(TsRustInstallError::new(TsRustInstallStep::Install, format!("invalid {} version \"{}\"", engine.id, release.version)).into());
    }
    let staging = path::join(&[&ts_rust_staging_dir(engine_dir), &format!("{}-{}", release.version, crypto::random_uuid())]);
    let installed = install_through(engine, engine_dir, release, deps, &options, &staging).await;
    let _ = fs::rm(&staging, RmOptions::RECURSIVE_FORCE).await;
    installed
}

/// [`install_ts_rust_release`] but for removing `staging`.
async fn install_through(
    engine: &TsCheckerEngineSpec,
    engine_dir: &str,
    release: &TsRustRelease,
    deps: &TsRustInstallerDeps,
    options: &InstallTsRustOptions,
    staging: &str,
) -> Result<PluginInstalledVersion> {
    let binary_name = engine.binary_name(options.platform.as_deref().unwrap_or_else(|| rt::process::platform()));
    let package = path::join(&[staging, "package.tgz"]);
    step(TsRustInstallStep::Download, DOWNLOAD_TIMEOUT_MS, &options.signal, async |bounded: AbortSignal| {
        fs::mkdir(staging, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        (deps.fetch_tarball)(release.tarball.clone(), package.clone(), bounded).await
    })
    .await?;

    step(TsRustInstallStep::Integrity, 0, &options.signal, async |_: AbortSignal| {
        let actual = sha512_base64(&package).await?;
        if !sha512_digests(&release.integrity).contains(&actual) {
            return Err(Error::new("the download does not match the registry's sha512 integrity"));
        }
        Ok(())
    })
    .await?;

    let extract = path::join(&[staging, "extract"]);
    let install_dir = path::join(&[&extract, engine.package_dir]);
    let binary = path::join(&[&install_dir, binary_name]);
    step(TsRustInstallStep::Extract, EXTRACT_TIMEOUT_MS, &options.signal, async |bounded: AbortSignal| {
        fs::mkdir(&extract, MkdirOptions::new().mode(0o700)).await?;
        // Relative archive path with cwd: GNU tar would read a `C:`-style path as a remote host.
        run("tar", &["-xzf", "package.tgz", "-C", "extract"], staging, bounded).await?;
        if !fs::stat(&binary).await.is_ok_and(|info| info.is_file()) {
            // The path inside the package: `lib/tsc` (tsc-rs), `tsrs`.
            let inside: Vec<&str> = engine.package_dir.split('/').skip(1).chain([binary_name]).collect();
            return Err(Error::new(format!("the package has no {}", inside.join("/"))));
        }
        fs::chmod(&install_dir, 0o755).await?;
        fs::chmod(&binary, 0o755).await
    })
    .await?;

    step(TsRustInstallStep::SmokeTest, 0, &options.signal, async |_: AbortSignal| {
        let timeout_ms = options.smoke_test_timeout_ms.unwrap_or(SMOKE_TEST_TIMEOUT_MS);
        let smoke = SmokeTestOptions { cwd: install_dir.clone(), env: smoke_test_env(&options.env), timeout_ms, signal: options.signal.clone() };
        let result = (deps.run_smoke_test)(binary.clone(), smoke).await?;
        let id = engine.id;
        if let Some(code) = result.spawn_error.filter(|code| !code.is_empty()) {
            return Err(Error::new(format!("{id} --version failed to start ({code})")));
        }
        if result.timed_out {
            return Err(Error::new(format!("{id} --version did not finish within {}s", seconds(timeout_ms))));
        }
        match result.exit_code {
            Some(0) => {}
            Some(code) => return Err(Error::new(format!("{id} --version exited with code {code}"))),
            None => return Err(Error::new(format!("{id} --version exited with a signal"))),
        }
        if !result.stdout.split('\n').any(|line| line.starts_with("Version ")) {
            return Err(Error::new(format!("{id} --version printed no version line")));
        }
        Ok(())
    })
    .await?;

    step(TsRustInstallStep::Install, 0, &options.signal, async |_: AbortSignal| {
        let versions = ts_rust_versions_dir(engine_dir);
        let target = path::join(&[&versions, &release.version]);
        fs::mkdir(&versions, MkdirOptions::RECURSIVE).await?;
        let replaced = path::join(&[staging, "replaced"]);
        let had_target = match fs::rename(&target, &replaced).await {
            Ok(()) => true,
            Err(error) if error.code() == Some("ENOENT") => false,
            Err(error) => return Err(error),
        };
        if let Err(error) = fs::rename(&install_dir, &target).await {
            if had_target {
                let _ = fs::rename(&replaced, &target).await;
            }
            return Err(error);
        }
        Ok(())
    })
    .await?;
    Ok(PluginInstalledVersion {
        version: release.version.clone(),
        integrity: release.integrity.clone(),
        installed_at: (deps.now)().to_iso_string()?,
        ..Default::default()
    })
}

/// Delete every `versions/*` dir of the engine not named in `keep`.
pub async fn prune_ts_rust_versions(engine_dir: &str, keep: &[String]) -> Result<()> {
    let dir = ts_rust_versions_dir(engine_dir);
    let names = match fs::readdir(&dir).await {
        Err(error) if error.code() == Some("ENOENT") => vec![],
        names => names?,
    };
    for name in names {
        if !keep.contains(&name) {
            fs::rm(&path::join(&[&dir, &name]), RmOptions::RECURSIVE_FORCE).await?;
        }
    }
    Ok(())
}

/// Delete the engine's `versions/` entirely ("Remove downloads").
pub async fn remove_ts_rust_versions(engine_dir: &str) -> Result<()> {
    fs::rm(&ts_rust_versions_dir(engine_dir), RmOptions::RECURSIVE_FORCE).await
}

/// Empty the engine's staging dir: whatever is in it was left by a daemon that stopped mid-install.
pub async fn clear_ts_rust_staging(engine_dir: &str) -> Result<()> {
    fs::rm(&ts_rust_staging_dir(engine_dir), RmOptions::RECURSIVE_FORCE).await
}

/// Registry access over `fetch_impl` (default: the global fetch), with the real smoke-test runner and clock. The box tooling provisioner
/// takes an injected fetch through this.
pub fn ts_rust_installer_deps_with_fetch(fetch_impl: Option<FetchFn>) -> TsRustInstallerDeps {
    let fetch_impl = fetch_impl.unwrap_or_else(global_fetch);
    let fetch_tarball = fetch_impl.clone();
    TsRustInstallerDeps {
        fetch_json: Rc::new(move |url, signal| {
            let fetch_impl = fetch_impl.clone();
            Box::pin(async move {
                let init = RequestInit { signal: Some(signal), headers: [("accept", "application/json")].into(), ..Default::default() };
                let response = fetch_impl(url.clone(), init).await?;
                if !response.ok() {
                    return Err(Error::new(format!("HTTP {} from {url}", response.status())));
                }
                response.json().await
            })
        }),
        fetch_tarball: Rc::new(move |url, dest, signal| {
            let fetch_impl = fetch_tarball.clone();
            Box::pin(async move {
                let response = fetch_impl(url.clone(), RequestInit { signal: Some(signal.clone()), ..Default::default() }).await?;
                let Some(body) = response.body().filter(|_| response.ok()) else {
                    return Err(Error::new(format!("HTTP {} from {url}", response.status())));
                };
                let file = create_write_stream(&dest, WriteStreamOptions { mode: Some(0o600), ..Default::default() });
                pipeline_with(&[&body.to_readable(), &*file], PipelineOptions { signal: Some(signal), ..Default::default() }).await
            })
        }),
        run_smoke_test: Rc::new(|binary, options| Box::pin(async move { run_version_command(&binary, options).await })),
        now: Rc::new(Date::now),
    }
}

/// Real registry access over the global fetch. Used by the daemon, never by the tests.
pub fn default_ts_rust_installer_deps() -> TsRustInstallerDeps {
    ts_rust_installer_deps_with_fetch(None)
}

/// `<binary> --version`: no shell, exactly the given env, SIGKILL on timeout. Fails only where Node's `spawn` throws (`spawn ENOEXEC`).
pub async fn run_version_command(binary: &str, options: SmokeTestOptions) -> Result<SmokeTestResult> {
    let options = ExecFileOptions {
        cwd: Some(options.cwd),
        env: Some(options.env),
        timeout: options.timeout_ms,
        kill_signal: Some(SIGKILL),
        signal: Some(options.signal),
        max_buffer: Some(1024 * 1024),
        ..Default::default()
    };
    let error = match exec_file(binary, &["--version"], options).await {
        Ok(output) => return Ok(SmokeTestResult { exit_code: Some(0), stdout: output.stdout, ..Default::default() }),
        Err(error) => error,
    };
    let Some(failed) = error.downcast_ref::<ExecException>() else { return Err(error) };
    let stdout = failed.stdout.clone();
    if let Some(code) = error.code() {
        return Ok(SmokeTestResult { stdout, spawn_error: Some(code.to_owned()), ..Default::default() });
    }
    Ok(SmokeTestResult { exit_code: failed.exit_code, stdout, timed_out: failed.killed && failed.signal == Some(SIGKILL), spawn_error: None })
}

/// `Math.round(ms / 1000)`.
fn seconds(ms: i64) -> i64 {
    num::round_i64(ms as f64 / 1000.0)
}

/// Run one install step: abort-aware, bounded by `timeout_ms` (0 = no own bound), and any failure answered as a [`TsRustInstallError`] for
/// that step.
async fn step<T>(name: TsRustInstallStep, timeout_ms: i64, signal: &AbortSignal, body: impl AsyncFnOnce(AbortSignal) -> Result<T>) -> Result<T> {
    let timeout = (timeout_ms > 0).then(|| AbortSignal::timeout(timeout_ms));
    let bounded = timeout.as_ref().map_or_else(|| signal.clone(), |timeout| AbortSignal::any(&[signal.clone(), timeout.clone()]));
    let result = if signal.aborted() { Err(Error::new("cancelled")) } else { body(bounded).await };
    result.map_err(|error| {
        if error.is::<TsRustInstallError>() {
            return error;
        }
        let message = if signal.aborted() {
            "cancelled".to_owned()
        } else if timeout.is_some_and(|timeout| timeout.aborted()) {
            format!("timed out after {}s", seconds(timeout_ms))
        } else {
            error.message().to_owned()
        };
        TsRustInstallError::new(name, message).into()
    })
}

async fn run(command: &str, args: &[&str], cwd: &str, signal: AbortSignal) -> Result<()> {
    let options = ExecFileOptions { cwd: Some(cwd.to_owned()), signal: Some(signal), max_buffer: Some(4 * 1024 * 1024), ..Default::default() };
    let Err(error) = exec_file(command, args, options).await else { return Ok(()) };
    // What `spawn` threw: `execFile`'s callback never runs.
    let Some(failed) = error.downcast_ref::<ExecException>() else { return Err(error) };
    let detail = rt::re!(r"\r?\n").split(str16::trim(&failed.stderr)).first().copied().unwrap_or_default();
    Err(Error::new(format!("{command} failed: {}", if detail.is_empty() { error.message() } else { detail })))
}

/// The base64 sha512 digests an SRI string names (other algorithms are ignored).
pub fn sha512_digests(integrity: &str) -> Vec<String> {
    let tokens = integrity.split(str16::is_whitespace).filter_map(|token| token.strip_prefix("sha512-"));
    tokens.filter_map(|token| token.split('?').next()).filter(|digest| !digest.is_empty()).map(str::to_owned).collect()
}

/// The base64 sha512 of a file's bytes, as an SRI digest names it.
pub async fn sha512_base64(file: &str) -> Result<String> {
    let mut hash = crypto::sha512();
    let mut chunks = create_read_stream(file, ReadStreamOptions::default()).iter();
    while let Some(chunk) = chunks.next().await {
        hash.push(chunk?);
    }
    Ok(hash.digest_base64())
}

fn field<'v>(value: Option<&'v Value>, key: &str) -> Option<&'v Value> {
    value?.as_object()?.get(key)
}

#[cfg(test)]
#[path = "installer_test.rs"]
mod installer_test;
