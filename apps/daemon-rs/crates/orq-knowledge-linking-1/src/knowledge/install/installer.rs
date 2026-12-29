//! Port of apps/daemon/src/knowledge/install/installer.ts
//!
//! Verified install of the Knowledge Graph runtime, in the ts-rust installer's discipline: every network access and
//! every child process goes through injected deps (the tests use fixtures), a release is built in `.tmp/<version>-<uuid>/`, verified and smoke-tested
//! there, and only then renamed into `versions/<version>/`. Any failure removes the staging dir and leaves `versions/` as it was. Which version is
//! current is the plugins service's business (plugins.json).
//!
//! Layout under `knowledge_runtime_dir(appdir)`:
//!
//! ```text
//! versions/<mykg>/venv/         the relocatable venv with `mykg==<mykg>` and the prompt overlay
//! versions/<mykg>/models/       the embedding model (`<models>/Xenova/multilingual-e5-small/…`); an update check that finds another model here
//!                               replaces only this dir (`install_knowledge_model`)
//! versions/<mykg>/tiktoken/     tiktoken's cache (`TIKTOKEN_CACHE_DIR`): the encodings myKG loads, hash-checked, under tiktoken's own names
//!                               (sha1 of the URL)
//! versions/<mykg>/runtime.json written last, after the smoke test: what was installed
//! python/                       uv's managed CPython (`UV_PYTHON_INSTALL_DIR`), shared by the venvs (a venv points at its interpreter by
//!                               absolute path)
//! home/                         HOME and the XDG dirs of every uv and myKG child
//! .tmp/                         staging (uv itself, its cache, the venv being built); emptied on start
//! ```
//!
//! uv is downloaded per install from its GitHub release (pinned, sha256 checked against both Orquester's pin and the release's published `.sha256`)
//! and discarded with the staging dir. The pinned myKG installs from a shipped lock with every artifact's hash (`--require-hashes`); a newer patch of
//! the same minor line installs its PyPI wheel by sha256 with the lock's other entries, hashes included, as constraints (a dependency the lock lacks
//! fails the install). Only wheels: nothing is built from source (`--no-build`; a build's own dependencies carry no hash). The smoke test runs `mykg
//! --help`, then has the installed myKG load and validate the config linking generates (its profile, its LLM adapter, its tiktoken encoding from the
//! cache, offline), with no extraction and no LLM call. Children get a built-from-scratch env (never the daemon's own): no credentials in argv or
//! env, nothing written under the daemon user's HOME.
use super::overlay::{MYKG_PROMPTS_ROOT, apply_overlay, overlay_applied, overlay_digest};
use super::pins::{
    EMBEDDING_MODEL, EmbeddingModelSpec, MYKG_LINE, MYKG_LOCKS, MYKG_PACKAGE, MYKG_PINNED_VERSION, MYKG_PINNED_WHEEL_SHA256, PYPI, PYTHON_VERSION,
    TIKTOKEN_ENCODINGS, TiktokenEncodingSpec, UvBuild, tiktoken_cache_key,
};
use crate::knowledge::linking::mykg_config::{MYKG_PROFILE, MykgConfigOptions, write_mykg_config};
use crate::knowledge::ports::KnowledgeRuntime;
use orq_agent_host_checkpoints_1::plugins::updater::PluginRelease;
use orq_api_5::api_pkg::KNOWLEDGE_CONCURRENCY_DEFAULT;
use orq_config_3::config_pkg::PluginInstalledVersion;
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::fetch::{FetchFn, RequestInit, Response, global_fetch};
use rt::fs::{self, MkdirOptions, ReadStreamOptions, RmOptions, WriteFileOptions, WriteStreamOptions, create_read_stream, create_write_stream};
use rt::json::{self, Value};
use rt::process::{ExecException, ExecFileOptions, SIGKILL, exec_file};
use rt::stream::{PipelineOptions, pipeline_with};
use rt::{Env, Error, ErrorClass, LocalBoxFuture, Regex, Result, crypto, num, path, re, str16, uri};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Map;
use std::borrow::Cow;
use std::rc::Rc;
use std::sync::LazyLock;

const REGISTRY_TIMEOUT_MS: i64 = 30_000;
const DOWNLOAD_TIMEOUT_MS: i64 = 10 * 60_000;
const EXTRACT_TIMEOUT_MS: i64 = 2 * 60_000;
const PYTHON_TIMEOUT_MS: i64 = 10 * 60_000;
const VENV_TIMEOUT_MS: i64 = 2 * 60_000;
const PACKAGES_TIMEOUT_MS: i64 = 20 * 60_000;
const KNOWLEDGE_SMOKE_TEST_TIMEOUT_MS: i64 = 60_000;

/// The shipped `knowledge/install/locks/`: the hashed lock of each shipped myKG version.
pub static MYKG_LOCKS_DIR: LazyLock<String> = LazyLock::new(|| rt::assets::path("knowledge/install/locks/"));

rt::string_enum! {
    /// Which install step failed; recorded as `last_error.step`.
    pub enum KnowledgeInstallStep {
        Registry = "registry",
        Download = "download",
        Integrity = "integrity",
        Extract = "extract",
        Python = "python",
        Venv = "venv",
        Packages = "packages",
        Overlay = "overlay",
        Tiktoken = "tiktoken",
        SmokeTest = "smoke-test",
        Model = "model",
        Install = "install",
    }
}

/// An install step that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeInstallError {
    pub step: KnowledgeInstallStep,
    pub message: String,
}
impl KnowledgeInstallError {
    /// `new KnowledgeInstallError(step, message)`.
    pub fn new(step: KnowledgeInstallStep, message: impl Into<String>) -> Self {
        Self { step, message: message.into() }
    }
}
impl ErrorClass for KnowledgeInstallError {
    fn name(&self) -> Cow<'static, str> {
        "KnowledgeInstallError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("step".to_owned(), self.step.as_str().into())])
    }
}

/// A myKG release resolved from PyPI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MykgRelease {
    pub version: String,
    /// sha256 hex of the release's `py3-none-any` wheel.
    pub wheel_sha256: String,
}
impl PluginRelease for MykgRelease {
    fn version(&self) -> &str {
        &self.version
    }
}

/// How a child ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandResult {
    /// The exit code, or `None` when killed by a signal or never started.
    pub exit_code: Option<i64>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// The spawn error code (ENOENT, EACCES, …) when the command did not start.
    pub spawn_error: Option<String>,
}

/// How to run a child.
#[derive(Clone, Debug)]
pub struct CommandOptions {
    pub cwd: String,
    /// Exactly the child's env.
    pub env: Env,
    pub timeout_ms: i64,
    pub signal: AbortSignal,
}

/// [`KnowledgeInstallerDeps::fetch_json`]; alone it is TS's `Pick<KnowledgeInstallerDeps, "fetchJson">`.
pub type FetchJson = Rc<dyn Fn(String, AbortSignal) -> LocalBoxFuture<'static, Result<Value>>>;
/// [`KnowledgeInstallerDeps::fetch_text`].
pub type FetchText = Rc<dyn Fn(String, AbortSignal) -> LocalBoxFuture<'static, Result<String>>>;
/// [`KnowledgeInstallerDeps::download`].
pub type Download = Rc<dyn Fn(String, String, AbortSignal) -> LocalBoxFuture<'static, Result<()>>>;
/// [`KnowledgeInstallerDeps::run`].
pub type RunCommand = Rc<dyn Fn(String, Vec<String>, CommandOptions) -> LocalBoxFuture<'static, Result<CommandResult>>>;

/// The installer's network, process runner and clock.
#[derive(Clone)]
pub struct KnowledgeInstallerDeps {
    /// `(url, signal)`.
    pub fetch_json: FetchJson,
    /// `(url, signal)`.
    pub fetch_text: FetchText,
    /// `(url, dest, signal)`: stream `url` into the file `dest`.
    pub download: Download,
    /// `(command, args, options)`: run it (no shell) with exactly `options.env`, killed after `timeout_ms` or on `signal`.
    pub run: RunCommand,
    pub now: Rc<dyn Fn() -> Date>,
}

/// [`KnowledgeRuntimeManifest`]'s `overlay`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeManifestOverlay {
    pub line: String,
    pub digest: String,
    pub files: Vec<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// [`KnowledgeRuntimeManifest`]'s `embeddingModel`. The prefixes and token limit are recorded since multilingual-e5-small (absent before).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeManifestModel {
    pub id: String,
    pub revision: String,
    #[serde(with = "rt::serde_ext::int")]
    pub dimensions: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passage_prefix: Option<String>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
}

/// What `versions/<v>/runtime.json` records; written only after the smoke test passed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeRuntimeManifest {
    /// 1.
    #[serde(with = "rt::serde_ext::int")]
    pub schema: i64,
    pub mykg_version: String,
    pub wheel_sha256: String,
    pub uv_version: String,
    pub python: String,
    pub overlay: KnowledgeManifestOverlay,
    pub embedding_model: KnowledgeManifestModel,
    /// The tiktoken encodings in `tiktoken/` (absent in a manifest written before they were prefetched).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tiktoken_encodings: Option<Vec<String>>,
    pub installed_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

const MANIFEST_FILE: &str = "runtime.json";

// paths

/// `<runtime dir>/versions`.
pub fn knowledge_versions_dir(runtime_dir: &str) -> String {
    path::join(&[runtime_dir, "versions"])
}

/// `<runtime dir>/versions/<version>`.
pub fn knowledge_version_dir(runtime_dir: &str, version: &str) -> String {
    path::join(&[&knowledge_versions_dir(runtime_dir), version])
}

/// `<runtime dir>/.tmp`.
pub fn knowledge_staging_dir(runtime_dir: &str) -> String {
    path::join(&[runtime_dir, ".tmp"])
}

/// uv's managed CPython installs, shared by every version's venv.
pub fn knowledge_python_dir(runtime_dir: &str) -> String {
    path::join(&[runtime_dir, "python"])
}

/// HOME (and the XDG dirs) of every uv and myKG child the runtime runs.
pub fn knowledge_home_dir(runtime_dir: &str) -> String {
    path::join(&[runtime_dir, "home"])
}

/// The runtime an installed version provides (paths, and the model as `model` describes it, the pinned one by default; see
/// [`knowledge_runtime_ready`]). `model_ready`: false when the model's files are not in place (TS's default is true).
pub fn knowledge_runtime_of(runtime_dir: &str, version: &str, model: Option<&EmbeddingModelSpec>, model_ready: bool) -> KnowledgeRuntime {
    let model = model.unwrap_or(&EMBEDDING_MODEL);
    let dir = knowledge_version_dir(runtime_dir, version);
    KnowledgeRuntime {
        mykg_version: version.to_owned(),
        mykg_bin: path::join(&[&dir, "venv", "bin", "mykg"]),
        python_bin: path::join(&[&dir, "venv", "bin", "python"]),
        embedding_model_dir: path::join(&[&dir, "models"]),
        embedding_model_id: model.id.clone(),
        embedding_dimensions: model.dimensions,
        embedding_model_ready: Some(model_ready),
        embedding_query_prefix: Some(model.query_prefix.clone()),
        embedding_passage_prefix: Some(model.passage_prefix.clone()),
        embedding_max_tokens: Some(model.max_tokens),
        embedding_thresholds: Some(model.thresholds),
        tiktoken_cache_dir: path::join(&[&dir, "tiktoken"]),
    }
}

/// A supported `runtime.json`, unknown fields included (a rewrite keeps them); `None` when unreadable.
pub async fn read_knowledge_manifest(version_dir: &str) -> Option<KnowledgeRuntimeManifest> {
    /// `map[key]`, taken out; the default when it is missing or something else.
    fn take<T: DeserializeOwned + Default>(map: &mut Map<String, Value>, key: &str) -> T {
        map.shift_remove(key).and_then(|value| json::from_value(value).ok()).unwrap_or_default()
    }
    let mut manifest = read_manifest(version_dir).await?;
    let digest = field(manifest.get("overlay"), "digest").and_then(Value::as_str).unwrap_or_default().to_owned();
    Some(KnowledgeRuntimeManifest {
        schema: manifest.shift_remove("schema").as_ref().and_then(json::int).unwrap_or_default(),
        mykg_version: take(&mut manifest, "mykgVersion"),
        wheel_sha256: take(&mut manifest, "wheelSha256"),
        uv_version: take(&mut manifest, "uvVersion"),
        python: take(&mut manifest, "python"),
        overlay: KnowledgeManifestOverlay { digest, ..take(&mut manifest, "overlay") },
        embedding_model: take(&mut manifest, "embeddingModel"),
        tiktoken_encodings: take(&mut manifest, "tiktokenEncodings"),
        installed_at: take(&mut manifest, "installedAt"),
        extra: manifest,
    })
}

/// [`read_knowledge_manifest`], as it is on disk.
async fn read_manifest(version_dir: &str) -> Option<Map<String, Value>> {
    let text = fs::read_file_to_string(&path::join(&[version_dir, MANIFEST_FILE])).await.ok()?;
    let Value::Object(manifest) = json::parse(&text).ok()? else { return None };
    let supported = manifest.get("schema").and_then(json::int) == Some(1)
        && manifest.get("mykgVersion").is_some_and(Value::is_string)
        && field(manifest.get("overlay"), "digest").is_some_and(Value::is_string);
    supported.then_some(manifest)
}

/// What the readiness checks compare an installed version with.
#[derive(Clone, Debug, Default)]
pub struct KnowledgeReadyOptions {
    /// The overlay it was installed with must be this one (an Orquester update that changes the prompts repairs it).
    pub overlay_digest_now: Option<String>,
    /// The model it must hold: the pinned one by default. [`knowledge_mykg_ready`] ignores it.
    pub model: Option<EmbeddingModelSpec>,
    /// Every one must be in its tiktoken cache at its pinned size (a runtime without them still runs: tiktoken would fetch them).
    pub encodings: Option<Vec<TiktokenEncodingSpec>>,
}

/// Whether myKG of `version` is installed and runs, whatever its embedding model: its manifest (written after the smoke test) names it, and its mykg
/// entry point and python (through the venv's link to the shared interpreter) are there; plus what `options` asks.
pub async fn knowledge_mykg_ready(runtime_dir: &str, version: &str, options: &KnowledgeReadyOptions) -> bool {
    let Some(manifest) = read_knowledge_manifest(&knowledge_version_dir(runtime_dir, version)).await else { return false };
    if manifest.mykg_version != version || options.overlay_digest_now.as_ref().is_some_and(|digest| *digest != manifest.overlay.digest) {
        return false;
    }
    let runtime = knowledge_runtime_of(runtime_dir, version, None, true);
    if !is_file(&runtime.mykg_bin).await || !is_file(&runtime.python_bin).await {
        return false;
    }
    for encoding in options.encodings.iter().flatten() {
        if !is_file_of(&path::join(&[&runtime.tiktoken_cache_dir, &tiktoken_cache_key(&encoding.url)]), encoding.size).await {
            return false;
        }
    }
    true
}

/// Whether `version` holds `model` (the pinned one by default): its manifest names that model and revision (an install from before a model change
/// names another), and every file has its pinned size (the hashes were checked when they were downloaded).
pub async fn knowledge_model_ready(runtime_dir: &str, version: &str, model: Option<&EmbeddingModelSpec>) -> bool {
    let model = model.unwrap_or(&EMBEDDING_MODEL);
    let Some(manifest) = read_manifest(&knowledge_version_dir(runtime_dir, version)).await else { return false };
    let recorded = |key| field(manifest.get("embeddingModel"), key).and_then(Value::as_str);
    if manifest.get("mykgVersion").and_then(Value::as_str) != Some(version)
        || recorded("id") != Some(&model.id)
        || recorded("revision") != Some(&model.revision)
    {
        return false;
    }
    let model_dir = path::join(&[&knowledge_runtime_of(runtime_dir, version, Some(model), true).embedding_model_dir, &model.id]);
    for file in &model.files {
        if !is_file_of(&path::join(&[&model_dir, &file.path]), file.size).await {
            return false;
        }
    }
    true
}

/// Whether `version` is installed and complete: [`knowledge_mykg_ready`] (with the same options) and [`knowledge_model_ready`] for `options.model`.
pub async fn knowledge_runtime_ready(runtime_dir: &str, version: &str, options: &KnowledgeReadyOptions) -> bool {
    knowledge_mykg_ready(runtime_dir, version, options).await && knowledge_model_ready(runtime_dir, version, options.model.as_ref()).await
}

// env

/// Proxy and TLS settings a child may need to reach PyPI, GitHub and Hugging Face (no credentials of Orquester's).
const PASSTHROUGH_ENV: [&str; 12] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "LANG",
    "LC_ALL",
];

/// The base env of every runtime child: PATH, HOME/XDG inside the runtime dir, proxy/TLS passthrough.
pub fn knowledge_child_env(runtime_dir: &str, daemon_env: &Env) -> Env {
    let home = knowledge_home_dir(runtime_dir);
    let mut env = Env::from_iter([
        ("PATH".to_owned(), daemon_env.get("PATH").map_or("/usr/local/bin:/usr/bin:/bin", String::as_str).to_owned()),
        ("HOME".to_owned(), home.clone()),
        ("XDG_CONFIG_HOME".to_owned(), path::join(&[&home, ".config"])),
        ("XDG_CACHE_HOME".to_owned(), path::join(&[&home, ".cache"])),
        ("XDG_DATA_HOME".to_owned(), path::join(&[&home, ".local", "share"])),
        ("XDG_STATE_HOME".to_owned(), path::join(&[&home, ".local", "state"])),
        ("XDG_BIN_HOME".to_owned(), path::join(&[&home, ".local", "bin"])),
    ]);
    for key in PASSTHROUGH_ENV {
        if let Some(value) = daemon_env.get(key) {
            env.insert(key.to_owned(), value.clone());
        }
    }
    env.entry("LANG".to_owned()).or_insert_with(|| "C.UTF-8".to_owned());
    env
}

/// [`knowledge_child_env`] plus everything uv keeps inside the runtime dir.
fn uv_env(runtime_dir: &str, staging: &str, daemon_env: &Env) -> Env {
    let home = knowledge_home_dir(runtime_dir);
    let mut env = knowledge_child_env(runtime_dir, daemon_env);
    env.extend(
        [
            ("TMPDIR", path::join(&[staging, "tmp"])),
            ("UV_CACHE_DIR", path::join(&[staging, "uv-cache"])),
            ("UV_PYTHON_INSTALL_DIR", knowledge_python_dir(runtime_dir)),
            ("UV_PYTHON_BIN_DIR", path::join(&[&home, ".local", "bin"])),
            ("UV_TOOL_DIR", path::join(&[&home, "uv-tools"])),
            ("UV_TOOL_BIN_DIR", path::join(&[&home, ".local", "bin"])),
            ("UV_PYTHON_PREFERENCE", "only-managed".to_owned()),
            ("UV_NO_CONFIG", "1".to_owned()),
            ("UV_NO_PROGRESS", "1".to_owned()),
            ("UV_NO_MODIFY_PATH", "1".to_owned()),
            // The cache goes with the staging dir: copy, never link into it.
            ("UV_LINK_MODE", "copy".to_owned()),
        ]
        .map(|(key, value)| (key.to_owned(), value)),
    );
    env
}

/// The env myKG runs with inside a version's venv (the smoke test, and the linking runs' base).
pub fn mykg_env(runtime_dir: &str, venv_dir: &str, daemon_env: &Env) -> Env {
    let mut env = knowledge_child_env(runtime_dir, daemon_env);
    let path = format!("{}:{}", path::join(&[venv_dir, "bin"]), env.get("PATH").map_or("", String::as_str));
    env.insert("PATH".to_owned(), path);
    env.insert("VIRTUAL_ENV".to_owned(), venv_dir.to_owned());
    env.insert("PYTHONNOUSERSITE".to_owned(), "1".to_owned());
    env
}

// PyPI

/// The patch number of a plain release of the pinned minor line at or past the pinned one.
fn mykg_patch(version: &str) -> Option<f64> {
    let pattern = re!(r"^(\d+)\.(\d+)\.(\d+)$");
    let patch = |version: &str| {
        let release = pattern.exec(version)?;
        (format!("{}.{}", release.str(1), release.str(2)) == MYKG_LINE).then(|| num::number(release.str(3)))
    };
    patch(version).filter(|found| patch(MYKG_PINNED_VERSION).is_some_and(|pinned| *found >= pinned))
}

fn sha256_pattern() -> &'static Regex {
    re!(r"^[0-9a-f]{64}$")
}

/// The sha256 of a release's non-yanked `py3-none-any` wheel among its PyPI files.
fn wheel_sha256(files: Option<&Value>) -> Option<&str> {
    files?.as_array()?.iter().find_map(|file| {
        let text = |key| field(Some(file), key).and_then(Value::as_str);
        if text("packagetype") != Some("bdist_wheel") || field(Some(file), "yanked") == Some(&Value::Bool(true)) {
            return None;
        }
        text("filename").filter(|name| name.ends_with("-py3-none-any.whl"))?;
        json::get_str(file, &["digests", "sha256"]).filter(|sha| sha256_pattern().test(sha))
    })
}

/// The latest myKG release of the pinned minor line (at or past the pinned version, with a usable wheel), or exactly `pinned`. The pinned version
/// itself resolves without the network: its hash is Orquester's. Fails with a [`KnowledgeInstallError`] at `registry`.
pub async fn resolve_mykg_release(fetch_json: &FetchJson, signal: AbortSignal, pinned: Option<&str>) -> Result<MykgRelease> {
    let shipped = || MykgRelease { version: MYKG_PINNED_VERSION.to_owned(), wheel_sha256: MYKG_PINNED_WHEEL_SHA256.to_owned() };
    step(KnowledgeInstallStep::Registry, REGISTRY_TIMEOUT_MS, &signal, async |bounded: AbortSignal| {
        if pinned == Some(MYKG_PINNED_VERSION) {
            return Ok(shipped());
        }
        if let Some(pinned) = pinned {
            if mykg_patch(pinned).is_none() {
                return Err(Error::new(format!("myKG {pinned} is not a {MYKG_LINE}.x release Orquester can install")));
            }
            let meta = fetch_json(format!("{PYPI}/{MYKG_PACKAGE}/{}/json", uri::encode_uri_component(pinned)), bounded).await?;
            if json::get_str(&meta, &["info", "version"]) != Some(pinned) {
                return Err(Error::new(format!("PyPI has no {MYKG_PACKAGE} {pinned}")));
            }
            let Some(sha) = wheel_sha256(meta.get("urls")) else {
                return Err(Error::new(format!("{MYKG_PACKAGE} {pinned} has no usable wheel on PyPI")));
            };
            return Ok(MykgRelease { version: pinned.to_owned(), wheel_sha256: sha.to_owned() });
        }
        let index = fetch_json(format!("{PYPI}/{MYKG_PACKAGE}/json"), bounded).await?;
        let releases = match index.get("releases") {
            Some(Value::Object(releases)) => releases,
            // A list is an object with no version in it.
            Some(Value::Array(_)) => return Ok(shipped()),
            _ => return Err(Error::new("PyPI returned no myKG releases")),
        };
        let mut best: Option<(f64, &str, &str)> = None;
        for (version, files) in releases {
            let Some(patch) = mykg_patch(version) else { continue };
            // The pinned release is Orquester's tested one: always a candidate, with its own hash.
            let sha = if version == MYKG_PINNED_VERSION { Some(MYKG_PINNED_WHEEL_SHA256) } else { wheel_sha256(Some(files)) };
            if let Some(sha) = sha.filter(|_| best.is_none_or(|(newest, ..)| patch > newest)) {
                best = Some((patch, version, sha));
            }
        }
        // The pinned release always installs, even when PyPI lists nothing newer (or lists it oddly).
        Ok(best.map_or_else(shipped, |(_, version, sha)| MykgRelease { version: version.to_owned(), wheel_sha256: sha.to_owned() }))
    })
    .await
}

// install

/// Options of [`install_knowledge_runtime`].
#[derive(Clone, Debug, Default)]
pub struct InstallKnowledgeRuntimeOptions {
    /// The host's pinned uv build.
    pub uv: UvBuild,
    /// The daemon's env: only PATH and proxy/TLS settings reach the children.
    pub env: Env,
    pub signal: AbortSignal,
    /// The prompt overlay root and the locks dir (the shipped ones by default; tests pass fixtures).
    pub overlay_root: Option<String>,
    pub locks_dir: Option<String>,
    /// The embedding model and the tiktoken encodings (the pinned ones by default).
    pub model: Option<EmbeddingModelSpec>,
    pub encodings: Option<Vec<TiktokenEncodingSpec>>,
    /// A minute by default.
    pub smoke_test_timeout_ms: Option<i64>,
}

/// Download uv, install the managed Python, build the venv with `release`, overlay the prompts, prefetch tiktoken's encodings, smoke-test (`--help`
/// and the generated config), fetch the embedding model, and rename it all into `versions/<version>/`. A leftover dir of the same version (one the
/// state no longer names) is replaced. Returns the record to store as `current` (`integrity` is the wheel's `sha256:<hex>`); fails with a
/// [`KnowledgeInstallError`] naming the failed step.
///
/// The staging dir is removed at the end, so the caller must not drop this future half way: run it inside `rt::spawn`.
pub async fn install_knowledge_runtime(
    runtime_dir: &str,
    release: &MykgRelease,
    deps: &KnowledgeInstallerDeps,
    options: InstallKnowledgeRuntimeOptions,
) -> Result<PluginInstalledVersion> {
    if mykg_patch(&release.version).is_none() {
        return Err(KnowledgeInstallError::new(KnowledgeInstallStep::Install, format!("invalid myKG version \"{}\"", release.version)).into());
    }
    if !sha256_pattern().test(&release.wheel_sha256) {
        return Err(KnowledgeInstallError::new(KnowledgeInstallStep::Install, format!("invalid wheel sha256 for myKG {}", release.version)).into());
    }
    let staging = path::join(&[&knowledge_staging_dir(runtime_dir), &format!("{}-{}", release.version, crypto::random_uuid())]);
    let installed = install_through(runtime_dir, release, deps, &options, &staging).await;
    let _ = fs::rm(&staging, RmOptions::RECURSIVE_FORCE).await;
    installed
}

/// [`install_knowledge_runtime`] but for its checks of `release` and removing `staging`.
async fn install_through(
    runtime_dir: &str,
    release: &MykgRelease,
    deps: &KnowledgeInstallerDeps,
    options: &InstallKnowledgeRuntimeOptions,
    staging: &str,
) -> Result<PluginInstalledVersion> {
    let overlay_root = options.overlay_root.as_deref().unwrap_or(&MYKG_PROMPTS_ROOT);
    let locks_dir = options.locks_dir.as_deref().unwrap_or(&MYKG_LOCKS_DIR);
    let model = options.model.as_ref().unwrap_or(&EMBEDDING_MODEL);
    let encodings = options.encodings.as_deref().unwrap_or(TIKTOKEN_ENCODINGS);
    let (build, signal) = (&options.uv, &options.signal);
    let in_staging = |name: &str| path::join(&[staging, name]);
    let built = in_staging("runtime");
    let venv = path::join(&[&built, "venv"]);
    let tiktoken_dir = path::join(&[&built, "tiktoken"]);
    let archive = in_staging("uv.tar.gz");
    let env = uv_env(runtime_dir, staging, &options.env);
    let uv_bin = path::join(&[staging, "uv", &format!("uv-{}", build.target), "uv"]);
    let run_uv = async |name: KnowledgeInstallStep, timeout_ms: i64, args: Vec<String>| {
        step(name, timeout_ms, signal, async |bounded: AbortSignal| {
            let label = format!("uv {}", args.first().map_or("", String::as_str));
            let run = CommandOptions { cwd: staging.to_owned(), env: env.clone(), timeout_ms, signal: bounded };
            let result = (deps.run)(uv_bin.clone(), args, run).await?;
            assert_succeeded(&result, &label, timeout_ms)
        })
        .await
    };
    let args = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();

    step(KnowledgeInstallStep::Download, DOWNLOAD_TIMEOUT_MS, signal, async |bounded: AbortSignal| {
        fs::mkdir(&in_staging("tmp"), MkdirOptions::RECURSIVE.mode(0o700)).await?;
        fs::mkdir(&knowledge_home_dir(runtime_dir), MkdirOptions::RECURSIVE.mode(0o700)).await?;
        (deps.download)(build.url.clone(), archive.clone(), bounded).await
    })
    .await?;

    step(KnowledgeInstallStep::Integrity, REGISTRY_TIMEOUT_MS, signal, async |bounded: AbortSignal| {
        let published = (deps.fetch_text)(build.sha256_url.clone(), bounded).await?;
        let published = str16::trim(&published).split(str16::is_whitespace).next().unwrap_or_default().to_lowercase();
        if published != build.sha256 {
            return Err(Error::new(format!("uv {}'s published sha256 does not match the one Orquester pins", build.version)));
        }
        if sha256_hex(&archive).await? != build.sha256 {
            return Err(Error::new(format!("the uv {} download does not match its sha256", build.version)));
        }
        Ok(())
    })
    .await?;

    step(KnowledgeInstallStep::Extract, EXTRACT_TIMEOUT_MS, signal, async |bounded: AbortSignal| {
        fs::mkdir(&in_staging("uv"), MkdirOptions::new().mode(0o700)).await?;
        // Relative archive path with cwd: GNU tar would read a `C:`-style path as a remote host.
        run_tar(&["-xzf", "uv.tar.gz", "-C", "uv"], staging, knowledge_child_env(runtime_dir, &options.env), bounded).await?;
        if !is_file(&uv_bin).await {
            return Err(Error::new(format!("the uv archive has no uv-{}/uv", build.target)));
        }
        fs::chmod(&uv_bin, 0o755).await
    })
    .await?;

    run_uv(KnowledgeInstallStep::Python, PYTHON_TIMEOUT_MS, args(&["python", "install", PYTHON_VERSION, "--no-bin"])).await?;

    step(KnowledgeInstallStep::Venv, 0, signal, async |_: AbortSignal| fs::mkdir(&built, MkdirOptions::new().mode(0o700)).await).await?;
    let venv_args = ["venv", "--relocatable", "--no-project", "--python", PYTHON_VERSION, "--python-preference", "only-managed", &venv];
    run_uv(KnowledgeInstallStep::Venv, VENV_TIMEOUT_MS, args(&venv_args)).await?;

    let requirements = step(KnowledgeInstallStep::Packages, 0, signal, async |_: AbortSignal| write_requirements(staging, release, locks_dir).await).await?;
    let mut pip_args = args(&["pip", "install", "--python", &path::join(&[&venv, "bin", "python"]), "--compile-bytecode", "--no-build"]);
    pip_args.extend(requirements);
    run_uv(KnowledgeInstallStep::Packages, PACKAGES_TIMEOUT_MS, pip_args).await?;

    let overlay = step(KnowledgeInstallStep::Overlay, 0, signal, async |_: AbortSignal| {
        let prompts_dir = installed_prompts_dir(&venv).await?;
        let files = apply_overlay(MYKG_LINE, &prompts_dir, Some(overlay_root)).await?;
        if !overlay_applied(MYKG_LINE, &prompts_dir, Some(overlay_root)).await? {
            return Err(Error::new("the prompt overlay did not take"));
        }
        let digest = overlay_digest(MYKG_LINE, Some(overlay_root)).await?;
        Ok(KnowledgeManifestOverlay { line: MYKG_LINE.to_owned(), digest, files, ..Default::default() })
    })
    .await?;

    step(KnowledgeInstallStep::Tiktoken, DOWNLOAD_TIMEOUT_MS, signal, async |bounded: AbortSignal| {
        fs::mkdir(&tiktoken_dir, MkdirOptions::RECURSIVE).await?;
        for encoding in encodings {
            let dest = path::join(&[&tiktoken_dir, &tiktoken_cache_key(&encoding.url)]);
            (deps.download)(encoding.url.to_string(), dest.clone(), bounded.clone()).await?;
            if sha256_hex(&dest).await? != encoding.sha256 {
                return Err(Error::new(format!("tiktoken's {} encoding does not match its sha256", encoding.name)));
            }
        }
        Ok(())
    })
    .await?;

    step(KnowledgeInstallStep::SmokeTest, 0, signal, async |_: AbortSignal| {
        let timeout_ms = options.smoke_test_timeout_ms.unwrap_or(KNOWLEDGE_SMOKE_TEST_TIMEOUT_MS);
        let mut env = mykg_env(runtime_dir, &venv, &options.env);
        env.insert("TIKTOKEN_CACHE_DIR".to_owned(), tiktoken_dir.clone());
        let run = |cwd: &str| CommandOptions { cwd: cwd.to_owned(), env: env.clone(), timeout_ms, signal: signal.clone() };
        let help = (deps.run)(path::join(&[&venv, "bin", "mykg"]), args(&["--help"]), run(staging)).await?;
        assert_succeeded(&help, "mykg --help", timeout_ms)?;
        if !help.stdout.contains("extract-graph") {
            return Err(Error::new("mykg --help lists no extract-graph command"));
        }

        // The config linking writes, loaded and checked by this myKG from a dir of its own.
        let smoke_dir = in_staging("smoke");
        write_mykg_config(&smoke_dir, &MykgConfigOptions { concurrency: KNOWLEDGE_CONCURRENCY_DEFAULT, model: None }).await?;
        let check_args = args(&["-I", "-c", MYKG_CONFIG_CHECK, MYKG_PROFILE, &path::join(&[&smoke_dir, "intermediate"])]);
        let check = (deps.run)(path::join(&[&venv, "bin", "python"]), check_args, run(&smoke_dir)).await?;
        if check.spawn_error.is_some() || check.timed_out {
            assert_succeeded(&check, "the config check", timeout_ms)?;
        }
        if check.exit_code != Some(0) || config_check_profile(&check.stdout).as_deref() != Some(MYKG_PROFILE) {
            let mut detail = last_lines(output_of(&check));
            if detail.is_empty() {
                detail = check.exit_code.map_or_else(|| "exit by a signal".to_owned(), |code| format!("exit {code}"));
            }
            return Err(Error::new(format!("myKG {} rejected the generated config (profile {MYKG_PROFILE}): {detail}", release.version)));
        }
        Ok(())
    })
    .await?;

    step(KnowledgeInstallStep::Model, DOWNLOAD_TIMEOUT_MS, signal, async |bounded: AbortSignal| {
        fetch_model(&path::join(&[&built, "models"]), model, deps, bounded).await
    })
    .await?;

    let installed_at = (deps.now)().to_iso_string()?;
    step(KnowledgeInstallStep::Install, 0, signal, async |_: AbortSignal| {
        let manifest = KnowledgeRuntimeManifest {
            schema: 1,
            mykg_version: release.version.clone(),
            wheel_sha256: release.wheel_sha256.clone(),
            uv_version: build.version.clone(),
            python: PYTHON_VERSION.to_owned(),
            overlay,
            embedding_model: manifest_model(model),
            tiktoken_encodings: Some(encodings.iter().map(|encoding| encoding.name.to_string()).collect()),
            installed_at: installed_at.clone(),
            extra: Map::new(),
        };
        let text = format!("{}\n", json::stringify_pretty(&manifest, 2));
        fs::write_file_with(&path::join(&[&built, MANIFEST_FILE]), text, WriteFileOptions::new().mode(0o644)).await?;
        let target = knowledge_version_dir(runtime_dir, &release.version);
        fs::mkdir(&knowledge_versions_dir(runtime_dir), MkdirOptions::RECURSIVE).await?;
        let replaced = in_staging("replaced");
        let had_target = rename_if_there(&target, &replaced).await?;
        if let Err(error) = fs::rename(&built, &target).await {
            if had_target {
                let _ = fs::rename(&replaced, &target).await;
            }
            return Err(error);
        }
        Ok(())
    })
    .await?;
    Ok(installed_version(release, installed_at))
}

/// The record to store as `current`.
fn installed_version(release: &MykgRelease, installed_at: String) -> PluginInstalledVersion {
    let integrity = format!("sha256:{}", release.wheel_sha256);
    PluginInstalledVersion { version: release.version.clone(), integrity, installed_at, ..Default::default() }
}

/// Move `from` to `to`; false when there is no `from`.
async fn rename_if_there(from: &str, to: &str) -> Result<bool> {
    match fs::rename(from, to).await {
        Ok(()) => Ok(true),
        Err(error) if error.code() == Some("ENOENT") => Ok(false),
        Err(error) => Err(error),
    }
}

/// Download every file of `model` into `<models_dir>/<model id>/`, each checked against its sha256 and size.
async fn fetch_model(models_dir: &str, model: &EmbeddingModelSpec, deps: &KnowledgeInstallerDeps, signal: AbortSignal) -> Result<()> {
    for file in &model.files {
        let dest = path::join(&[models_dir, &model.id, &file.path]);
        fs::mkdir(&path::dirname(&dest), MkdirOptions::RECURSIVE).await?;
        (deps.download)(model.file_url(&file.path), dest.clone(), signal.clone()).await?;
        if fs::stat(&dest).await?.size != file.size || sha256_hex(&dest).await? != file.sha256 {
            return Err(Error::new(format!("{}/{} does not match its sha256", model.id, file.path)));
        }
    }
    Ok(())
}

fn manifest_model(model: &EmbeddingModelSpec) -> KnowledgeManifestModel {
    KnowledgeManifestModel {
        id: model.id.clone(),
        revision: model.revision.clone(),
        dimensions: model.dimensions,
        query_prefix: Some(model.query_prefix.clone()),
        passage_prefix: Some(model.passage_prefix.clone()),
        max_tokens: Some(model.max_tokens),
    }
}

/// Whether an install of `release` can be done by [`install_knowledge_model`]: that version is already in `versions/` from the same wheel, its myKG
/// is complete as an install of this Orquester would leave it (`options`: the shipped overlay's digest, every encoding), and only the model is
/// missing or another one (an install from before the model change).
pub async fn knowledge_model_repairable(runtime_dir: &str, release: &MykgRelease, options: &KnowledgeReadyOptions) -> bool {
    let manifest = read_manifest(&knowledge_version_dir(runtime_dir, &release.version)).await;
    manifest.is_some_and(|manifest| manifest.get("wheelSha256").and_then(Value::as_str) == Some(&release.wheel_sha256))
        && knowledge_mykg_ready(runtime_dir, &release.version, options).await
        && !knowledge_model_ready(runtime_dir, &release.version, options.model.as_ref()).await
}

/// Options of [`install_knowledge_model`].
#[derive(Clone, Debug, Default)]
pub struct InstallKnowledgeModelOptions {
    pub signal: AbortSignal,
    /// The pinned one by default.
    pub model: Option<EmbeddingModelSpec>,
}

/// Bring the model into the installed version alone (the venv, the managed Python and tiktoken's cache stay as they are): download it into staging,
/// check every file, swap it in for `versions/<version>/models/`, then rewrite the manifest (its other fields, unknown ones included, kept). Until
/// the manifest names the new model the version counts as having no model (search runs on text); a failure before the swap leaves the version
/// untouched, one after it puts the old models back. Returns the record to store as `current` (the same wheel's integrity); fails with a
/// [`KnowledgeInstallError`] naming the failed step. Like [`install_knowledge_runtime`], never dropped half way.
pub async fn install_knowledge_model(
    runtime_dir: &str,
    release: &MykgRelease,
    deps: &KnowledgeInstallerDeps,
    options: InstallKnowledgeModelOptions,
) -> Result<PluginInstalledVersion> {
    let staging = path::join(&[&knowledge_staging_dir(runtime_dir), &format!("{}-model-{}", release.version, crypto::random_uuid())]);
    let installed = install_model_through(runtime_dir, release, deps, &options, &staging).await;
    let _ = fs::rm(&staging, RmOptions::RECURSIVE_FORCE).await;
    installed
}

/// [`install_knowledge_model`] but for removing `staging`.
async fn install_model_through(
    runtime_dir: &str,
    release: &MykgRelease,
    deps: &KnowledgeInstallerDeps,
    options: &InstallKnowledgeModelOptions,
    staging: &str,
) -> Result<PluginInstalledVersion> {
    let model = options.model.as_ref().unwrap_or(&EMBEDDING_MODEL);
    let version_dir = knowledge_version_dir(runtime_dir, &release.version);
    let staged = path::join(&[staging, "models"]);
    step(KnowledgeInstallStep::Model, DOWNLOAD_TIMEOUT_MS, &options.signal, async |bounded: AbortSignal| {
        fs::mkdir(staging, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        fetch_model(&staged, model, deps, bounded).await
    })
    .await?;
    let installed_at = (deps.now)().to_iso_string()?;
    step(KnowledgeInstallStep::Install, 0, &options.signal, async |_: AbortSignal| {
        let mut manifest = read_manifest(&version_dir).await.unwrap_or_default();
        let recorded = |key: &str| manifest.get(key).and_then(Value::as_str);
        if recorded("mykgVersion") != Some(&release.version) || recorded("wheelSha256") != Some(&release.wheel_sha256) {
            return Err(Error::new(format!("myKG {} is not installed from the same wheel any more", release.version)));
        }
        let models = path::join(&[&version_dir, "models"]);
        let replaced = path::join(&[staging, "replaced-models"]);
        let had_models = rename_if_there(&models, &replaced).await?;
        let swapped = async {
            fs::rename(&staged, &models).await?;
            manifest.insert("embeddingModel".to_owned(), json::to_value(&manifest_model(model)));
            let target = path::join(&[&version_dir, MANIFEST_FILE]);
            let written = format!("{target}.{}.tmp", crypto::random_uuid());
            let text = format!("{}\n", json::stringify_pretty(&manifest, 2));
            fs::write_file_with(&written, text, WriteFileOptions::new().mode(0o644)).await?;
            if let Err(error) = fs::rename(&written, &target).await {
                fs::rm(&written, RmOptions::FORCE).await?;
                return Err(error);
            }
            Ok(())
        };
        if let Err(error) = swapped.await {
            let _ = fs::rm(&models, RmOptions::RECURSIVE_FORCE).await;
            if had_models {
                let _ = fs::rename(&replaced, &models).await;
            }
            return Err(error);
        }
        Ok(())
    })
    .await?;
    Ok(installed_version(release, installed_at))
}

/// The config check of the smoke test (`python -I -c <this> <profile> <intermediate dir>`, cwd = the dir holding the generated `mykg_config.yaml`).
/// Importing `mykg.config` finds that file, resolves the selected profile and reads every constant (a missing key raises); `mykg.pipeline` imports
/// every step module against it; `load_adapter` builds the profile's LLM adapter (the agent adapter only makes its inbox and outbox dirs: no call);
/// and the configured tiktoken encoding loads with tiktoken's downloader replaced, so only the prefetched cache can serve it. Prints one JSON line.
pub const MYKG_CONFIG_CHECK: &str = r#"
import json, sys
import tiktoken, tiktoken.load

def offline(blobpath):
    raise RuntimeError("tiktoken tried to download " + blobpath + ": it is not in the runtime's cache")

tiktoken.load.read_file = offline

import mykg.config as cfg
import mykg.pipeline
from mykg.llm.config import load_adapter

profile, intermediate = sys.argv[1], sys.argv[2]
selected = cfg.RAW.get("profile")
if selected != profile:
    raise SystemExit("the config selects profile %r, not %r" % (selected, profile))
adapter = load_adapter(intermediate_dir=intermediate)
encoding = tiktoken.get_encoding(cfg.CHUNK_TIKTOKEN_ENCODING)
encoding.encode("smoke test")
print(json.dumps({"config": str(cfg.CONFIG_PATH), "profile": selected, "provider": cfg.RAW.get("provider"),
                  "adapter": type(adapter).__name__, "encoding": encoding.name}))
"#;

/// The `profile` in the config check's report (its last stdout line); `None` when it printed none.
fn config_check_profile(stdout: &str) -> Option<String> {
    let line = re!(r"\r?\n").split(str16::trim(stdout)).last().copied().unwrap_or_default();
    Some(field(json::parse(line).ok().as_ref(), "profile")?.as_str()?.to_owned())
}

/// The `uv pip install` arguments for `release`: the shipped lock with every hash when there is one for it; else its wheel by sha256, with every
/// other entry of the pinned lock (version, marker and hashes) as a constraint. uv checks a constraint's hashes, and `--require-hashes` refuses a
/// package with none, so no byte installs unverified on either path.
async fn write_requirements(staging: &str, release: &MykgRelease, locks_dir: &str) -> Result<Vec<String>> {
    let lock_of = |version: &str| MYKG_LOCKS.iter().find(|(locked, _)| *locked == version).map(|(_, file)| path::join(&[locks_dir, file]));
    if let Some(own) = lock_of(&release.version) {
        return Ok(vec!["--require-hashes".to_owned(), "-r".to_owned(), own]);
    }
    let Some(pinned_lock) = lock_of(MYKG_PINNED_VERSION) else {
        return Err(Error::new(format!("no lock for myKG {MYKG_PINNED_VERSION}")));
    };
    let constraints = path::join(&[staging, "constraints.txt"]);
    let requirements = path::join(&[staging, "requirements.txt"]);
    fs::write_file(&constraints, lock_without(&fs::read_file_to_string(&pinned_lock).await?, MYKG_PACKAGE)).await?;
    fs::write_file(&requirements, format!("{MYKG_PACKAGE}=={} --hash=sha256:{}\n", release.version, release.wheel_sha256)).await?;
    Ok(vec!["--require-hashes".to_owned(), "-r".to_owned(), requirements, "-c".to_owned(), constraints])
}

/// A hashed lock without `name`'s entry (its requirement line and the continuation lines under it) and comments.
fn lock_without(lock: &str, name: &str) -> String {
    let entry = format!("{name}==");
    let mut out = vec![];
    let mut dropping = false;
    for line in re!(r"\r?\n").split(lock) {
        if line.starts_with([' ', '\t']) {
            if !dropping {
                out.push(line);
            }
            continue;
        }
        dropping = line.starts_with(&entry) || line.starts_with('#');
        if !dropping && !str16::trim(line).is_empty() {
            out.push(line);
        }
    }
    format!("{}\n", out.join("\n"))
}

/// `<venv>/lib/python3.X/site-packages/mykg/prompts`.
async fn installed_prompts_dir(venv: &str) -> Result<String> {
    let lib = path::join(&[venv, "lib"]);
    for name in fs::readdir(&lib).await.unwrap_or_default() {
        if !re!(r"^python3\.\d+$").test(&name) {
            continue;
        }
        let dir = path::join(&[&lib, &name, "site-packages", MYKG_PACKAGE, "prompts"]);
        if fs::stat(&dir).await.is_ok_and(|info| info.is_directory()) {
            return Ok(dir);
        }
    }
    Err(Error::new("the installed myKG has no prompts directory"))
}

fn assert_succeeded(result: &CommandResult, label: &str, timeout_ms: i64) -> Result<()> {
    if let Some(code) = &result.spawn_error {
        return Err(Error::new(format!("{label} failed to start ({code})")));
    }
    if result.timed_out {
        return Err(Error::new(format!("{label} did not finish within {}s", seconds(timeout_ms))));
    }
    if result.exit_code == Some(0) {
        return Ok(());
    }
    let detail = last_lines(output_of(result));
    let code = result.exit_code.map_or_else(|| "a signal".to_owned(), |code| format!("code {code}"));
    let detail = if detail.is_empty() { detail } else { format!(": {detail}") };
    Err(Error::new(format!("{label} exited with {code}{detail}")))
}

/// `result.stderr || result.stdout`.
fn output_of(result: &CommandResult) -> &str {
    if result.stderr.is_empty() { &result.stdout } else { &result.stderr }
}

/// The last few non-empty lines of a child's output, capped, for an error message.
fn last_lines(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').map(str16::trim).filter(|line| !line.is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" | ");
    if str16::len(&tail) > 400 { format!("{}…", str16::slice(&tail, 0, 399)) } else { tail }
}

// prune, remove, staging

/// Delete every `versions/*` dir not named in `keep`.
pub async fn prune_knowledge_versions(runtime_dir: &str, keep: &[String]) -> Result<()> {
    let dir = knowledge_versions_dir(runtime_dir);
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

/// "Remove downloads": the whole runtime dir (versions, the managed Python, the children's HOME).
pub async fn remove_knowledge_runtime(runtime_dir: &str) -> Result<()> {
    fs::rm(runtime_dir, RmOptions::RECURSIVE_FORCE).await
}

/// Empty the staging dir: whatever is in it was left by a daemon that stopped mid-install.
pub async fn clear_knowledge_staging(runtime_dir: &str) -> Result<()> {
    fs::rm(&knowledge_staging_dir(runtime_dir), RmOptions::RECURSIVE_FORCE).await
}

// real deps

/// Network over `fetch_impl` (default: the global fetch), the real process runner and clock.
pub fn knowledge_installer_deps_with_fetch(fetch_impl: Option<FetchFn>) -> KnowledgeInstallerDeps {
    let fetch_impl = fetch_impl.unwrap_or_else(global_fetch);
    let (json_fetch, text_fetch) = (fetch_impl.clone(), fetch_impl.clone());
    KnowledgeInstallerDeps {
        fetch_json: Rc::new(move |url, signal| {
            let fetch_impl = json_fetch.clone();
            Box::pin(async move { get(&fetch_impl, &url, signal, Some("application/json")).await?.json().await })
        }),
        fetch_text: Rc::new(move |url, signal| {
            let fetch_impl = text_fetch.clone();
            Box::pin(async move { get(&fetch_impl, &url, signal, None).await?.text().await })
        }),
        download: Rc::new(move |url, dest, signal| {
            let fetch_impl = fetch_impl.clone();
            Box::pin(async move {
                let response = get(&fetch_impl, &url, signal.clone(), None).await?;
                let Some(body) = response.body() else {
                    return Err(Error::new(format!("HTTP {} from {url} had no body", response.status())));
                };
                let file = create_write_stream(&dest, WriteStreamOptions { mode: Some(0o644), ..Default::default() });
                pipeline_with(&[&body.to_readable(), &*file], PipelineOptions { signal: Some(signal), ..Default::default() }).await
            })
        }),
        run: Rc::new(|command, args, options| Box::pin(async move { run_command(&command, &args, options).await })),
        now: Rc::new(Date::now),
    }
}

/// A successful answer of `url`, redirects followed.
async fn get(fetch_impl: &FetchFn, url: &str, signal: AbortSignal, accept: Option<&str>) -> Result<Response> {
    let mut init = RequestInit { signal: Some(signal), ..Default::default() };
    if let Some(accept) = accept {
        init.headers = [("accept", accept)].into();
    }
    let response = fetch_impl(url.to_owned(), init).await?;
    if !response.ok() {
        return Err(Error::new(format!("HTTP {} from {url}", response.status())));
    }
    Ok(response)
}

/// The real deps over the global fetch. Used by the daemon, never by the unit tests.
pub fn default_knowledge_installer_deps() -> KnowledgeInstallerDeps {
    knowledge_installer_deps_with_fetch(None)
}

/// execFile: no shell, exactly the given env, SIGKILL on timeout, output captured (16 MB cap). Fails only where Node's `spawn` throws.
pub async fn run_command(command: &str, args: &[String], options: CommandOptions) -> Result<CommandResult> {
    let options = ExecFileOptions {
        cwd: Some(options.cwd),
        env: Some(options.env),
        timeout: options.timeout_ms,
        kill_signal: Some(SIGKILL),
        signal: Some(options.signal),
        max_buffer: Some(16 * 1024 * 1024),
        ..Default::default()
    };
    let error = match exec_file(command, args, options).await {
        Ok(output) => return Ok(CommandResult { exit_code: Some(0), stdout: output.stdout, stderr: output.stderr, ..Default::default() }),
        Err(error) => error,
    };
    let Some(failed) = error.downcast_ref::<ExecException>() else { return Err(error) };
    let (stdout, stderr) = (failed.stdout.clone(), failed.stderr.clone());
    if let Some(code) = error.code().filter(|code| *code != "ABORT_ERR") {
        return Ok(CommandResult { stdout, stderr, spawn_error: Some(code.to_owned()), ..Default::default() });
    }
    let timed_out = failed.killed && failed.signal == Some(SIGKILL);
    Ok(CommandResult { exit_code: failed.exit_code, stdout, stderr, timed_out, spawn_error: None })
}

// helpers

/// `Math.round(ms / 1000)`.
fn seconds(ms: i64) -> i64 {
    num::round_i64(ms as f64 / 1000.0)
}

/// Run one install step: abort-aware, bounded by `timeout_ms` (0 = no own bound), and any failure answered as a [`KnowledgeInstallError`] for that
/// step.
async fn step<T>(name: KnowledgeInstallStep, timeout_ms: i64, signal: &AbortSignal, body: impl AsyncFnOnce(AbortSignal) -> Result<T>) -> Result<T> {
    let timeout = (timeout_ms > 0).then(|| AbortSignal::timeout(timeout_ms));
    let bounded = timeout.as_ref().map_or_else(|| signal.clone(), |timeout| AbortSignal::any(&[signal.clone(), timeout.clone()]));
    let result = if signal.aborted() { Err(Error::new("cancelled")) } else { body(bounded).await };
    result.map_err(|error| {
        if error.is::<KnowledgeInstallError>() {
            return error;
        }
        let message = if signal.aborted() {
            "cancelled".to_owned()
        } else if timeout.is_some_and(|timeout| timeout.aborted()) {
            format!("timed out after {}s", seconds(timeout_ms))
        } else {
            error.message().to_owned()
        };
        KnowledgeInstallError::new(name, message).into()
    })
}

async fn run_tar(args: &[&str], cwd: &str, env: Env, signal: AbortSignal) -> Result<()> {
    let options =
        ExecFileOptions { cwd: Some(cwd.to_owned()), env: Some(env), signal: Some(signal), max_buffer: Some(4 * 1024 * 1024), ..Default::default() };
    let Err(error) = exec_file("tar", args, options).await else { return Ok(()) };
    // What `spawn` threw: `execFile`'s callback never runs.
    let Some(failed) = error.downcast_ref::<ExecException>() else { return Err(error) };
    let detail = re!(r"\r?\n").split(str16::trim(&failed.stderr)).first().copied().unwrap_or_default();
    Err(Error::new(format!("tar failed: {}", if detail.is_empty() { error.message() } else { detail })))
}

/// The sha256 hex of a file's bytes.
pub async fn sha256_hex(file: &str) -> Result<String> {
    let mut hash = crypto::sha256();
    let mut chunks = create_read_stream(file, ReadStreamOptions::default()).iter();
    while let Some(chunk) = chunks.next().await {
        hash.push(chunk?);
    }
    Ok(hash.digest_hex())
}

async fn is_file(path: &str) -> bool {
    fs::stat(path).await.is_ok_and(|info| info.is_file())
}

/// Whether `path` is a file of `size` bytes.
async fn is_file_of(path: &str, size: i64) -> bool {
    fs::stat(path).await.is_ok_and(|info| info.is_file() && info.size == size)
}

fn field<'v>(value: Option<&'v Value>, key: &str) -> Option<&'v Value> {
    value?.as_object()?.get(key)
}

#[cfg(test)]
#[path = "installer_test.rs"]
mod installer_test;
#[cfg(test)]
#[path = "live_test.rs"]
mod live_test;
