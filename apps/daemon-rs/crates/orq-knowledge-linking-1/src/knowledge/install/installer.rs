//! Port of apps/daemon/src/knowledge/install/installer.ts
//!
//! Verified install of the Knowledge Graph runtime (spec "Install and updates"), in the ts-rust installer's discipline: every network access and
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
//! versions/<mykg>/runtime.json  written last, after the smoke test: what was installed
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
use super::pins::{EMBEDDING_MODEL, EmbeddingModelSpec, TiktokenEncodingSpec, UvBuild};
use crate::knowledge::ports::KnowledgeRuntime;
use orq_agent_host_checkpoints_1::plugins::updater::PluginRelease;
use orq_config_3::config_pkg::PluginInstalledVersion;
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::fetch::FetchFn;
use rt::json::Value;
use rt::{Env, ErrorClass, LocalBoxFuture, Result, path};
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
    todo!()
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
    todo!()
}

/// Whether `version` holds `model` (the pinned one by default): its manifest names that model and revision (an install from before a model change
/// names another), and every file has its pinned size (the hashes were checked when they were downloaded).
pub async fn knowledge_model_ready(runtime_dir: &str, version: &str, model: Option<&EmbeddingModelSpec>) -> bool {
    todo!()
}

/// Whether `version` is installed and complete: [`knowledge_mykg_ready`] (with the same options) and [`knowledge_model_ready`] for `options.model`.
pub async fn knowledge_runtime_ready(runtime_dir: &str, version: &str, options: &KnowledgeReadyOptions) -> bool {
    todo!()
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
    todo!()
}

/// The env myKG runs with inside a version's venv (the smoke test, and the linking runs' base).
pub fn mykg_env(runtime_dir: &str, venv_dir: &str, daemon_env: &Env) -> Env {
    todo!()
}

// PyPI

/// The latest myKG release of the pinned minor line (at or past the pinned version, with a usable wheel), or exactly `pinned`. The pinned version
/// itself resolves without the network: its hash is Orquester's. Fails with a [`KnowledgeInstallError`] at `registry`.
pub async fn resolve_mykg_release(fetch_json: &FetchJson, signal: AbortSignal, pinned: Option<&str>) -> Result<MykgRelease> {
    todo!()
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
    todo!()
}

/// Whether an install of `release` can be done by [`install_knowledge_model`]: that version is already in `versions/` from the same wheel, its myKG
/// is complete as an install of this Orquester would leave it (`options`: the shipped overlay's digest, every encoding), and only the model is
/// missing or another one (retrieval spec P0.2: an install from before the model change).
pub async fn knowledge_model_repairable(runtime_dir: &str, release: &MykgRelease, options: &KnowledgeReadyOptions) -> bool {
    todo!()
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
    todo!()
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

// prune, remove, staging

/// Delete every `versions/*` dir not named in `keep`.
pub async fn prune_knowledge_versions(runtime_dir: &str, keep: &[String]) -> Result<()> {
    todo!()
}

/// "Remove downloads": the whole runtime dir (versions, the managed Python, the children's HOME).
pub async fn remove_knowledge_runtime(runtime_dir: &str) -> Result<()> {
    todo!()
}

/// Empty the staging dir: whatever is in it was left by a daemon that stopped mid-install.
pub async fn clear_knowledge_staging(runtime_dir: &str) -> Result<()> {
    todo!()
}

// real deps

/// Network over `fetch_impl` (default: the global fetch), the real process runner and clock.
pub fn knowledge_installer_deps_with_fetch(fetch_impl: Option<FetchFn>) -> KnowledgeInstallerDeps {
    todo!()
}

/// The real deps over the global fetch. Used by the daemon, never by the unit tests.
pub fn default_knowledge_installer_deps() -> KnowledgeInstallerDeps {
    knowledge_installer_deps_with_fetch(None)
}

/// execFile: no shell, exactly the given env, SIGKILL on timeout, output captured (16 MB cap).
pub async fn run_command(command: &str, args: &[String], options: CommandOptions) -> CommandResult {
    todo!()
}

/// The sha256 hex of a file's bytes.
pub async fn sha256_hex(file: &str) -> Result<String> {
    todo!()
}
