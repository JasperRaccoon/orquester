//! Port of apps/daemon/src/knowledge/install/testing.ts
//!
//! Test support for the Knowledge Graph runtime installer: a uv release tarball built on the spot, a tiny embedding-model fixture, an in-memory
//! network (GitHub release, PyPI, Hugging Face) and a fake process runner that plays uv (python install, venv, pip install), `mykg --help` and the
//! config check by writing (or reading) the files the real ones would. Nothing here touches the network or runs Python.
use super::installer::{CommandResult, KnowledgeInstallerDeps};
use super::pins::{EmbeddingModelSpec, TiktokenEncodingSpec, UvBuild};
use indexmap::{IndexMap, IndexSet};
use rt::abort::AbortSignal;
use rt::json::Value;
use rt::{Env, LocalBoxFuture, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Every prompt file myKG 0.4.10 ships (`src/mykg/prompts/**`).
pub const MYKG_0_4_PROMPT_FILES: &[&str] = &[
    "feedback/normalize_system.txt",
    "feedback/orphan_connect_system.txt",
    "feedback/schema_extend_system.txt",
    "feedback/schema_system.txt",
    "feedback/user_template.txt",
    "normalize/system.txt",
    "orphan/chunk_recovery_system.txt",
    "orphan/pair_confirm_system.txt",
    "orphan/schema_gap_system.txt",
    "pass1/system.txt",
    "pass2/system.txt",
    "schema_merge/harmonize_system.txt",
    "schema_merge/merge_harmonize_system.txt",
    "schema_merge/merge_quality_system.txt",
    "schema_merge/quality_system.txt",
];

/// The sha256 hex of `bytes`.
pub fn sha256(bytes: impl AsRef<[u8]>) -> String {
    todo!()
}

/// A new temporary directory; the caller removes it.
pub async fn temp_root(prefix: &str) -> Result<String> {
    todo!()
}

/// What [`make_uv_build`] made.
#[derive(Clone, Debug)]
pub struct FakeUvBuild {
    pub build: UvBuild,
    pub tgz: Vec<u8>,
}

/// A uv release archive (`uv-<target>/uv`, a shell script) under `dir`, and the build that names it. `target`: "x86_64-unknown-linux-gnu" by default.
pub async fn make_uv_build(dir: &str, target: Option<&str>) -> Result<FakeUvBuild> {
    todo!()
}

/// Options of [`make_model`]: `id` and `tag` make another one (an older or newer model).
#[derive(Clone, Copy, Debug, Default)]
pub struct FakeModelOptions<'a> {
    pub id: Option<&'a str>,
    pub tag: Option<&'a str>,
}

/// What [`make_model`] made: the files by path.
#[derive(Clone, Debug)]
pub struct FakeModel {
    pub spec: EmbeddingModelSpec,
    pub files: IndexMap<String, Vec<u8>>,
}

/// A two-file embedding model fixture.
pub fn make_model(options: FakeModelOptions<'_>) -> FakeModel {
    todo!()
}

/// What [`make_encodings`] made: the files by URL.
#[derive(Clone, Debug)]
pub struct FakeEncodings {
    pub specs: Vec<TiktokenEncodingSpec>,
    pub files: IndexMap<String, Vec<u8>>,
}

/// A one-encoding tiktoken fixture (its URL is served by the fake host).
pub fn make_encodings() -> FakeEncodings {
    todo!()
}

/// One child the fake host was asked to run.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeRunCall {
    pub command: String,
    pub args: Vec<String>,
    pub env: Env,
    pub cwd: String,
}

/// What the fake host was asked for, in order.
#[derive(Clone, Debug, Default)]
pub struct FakeKnowledgeCalls {
    pub json: Vec<String>,
    pub downloads: Vec<String>,
    pub texts: Vec<String>,
    pub run: Vec<FakeRunCall>,
}

/// [`FakeKnowledgeHost::on_download`]: `(url, signal)`.
pub type OnDownload = Rc<dyn Fn(String, AbortSignal) -> LocalBoxFuture<'static, Result<()>>>;

/// The in-memory network and process runner. The fields are the test's to change at any time.
pub struct FakeKnowledgeHost {
    /// To pass to the installer; a test may replace one of its functions.
    pub deps: RefCell<KnowledgeInstallerDeps>,
    /// Downloadable bytes by URL.
    pub downloads: RefCell<IndexMap<String, Vec<u8>>>,
    /// Text bodies by URL (the `.sha256` files).
    pub texts: RefCell<IndexMap<String, String>>,
    /// PyPI's myKG releases: version → its files' JSON as PyPI lists them.
    pub pypi: RefCell<IndexMap<String, Vec<Value>>>,
    pub calls: RefCell<FakeKnowledgeCalls>,
    /// Prompt files `pip install` leaves out of the package (a renamed prompt).
    pub omit_prompts: RefCell<IndexSet<String>>,
    /// What `mykg --help` answers.
    pub smoke: RefCell<CommandResult>,
    /// The tiktoken encodings the host serves (pass them to the installer).
    pub encodings: RefCell<Vec<TiktokenEncodingSpec>>,
    /// What the config check (`python -I -c …`) answers; `None` plays it: the generated config must be in cwd and select the profile named in argv,
    /// and every encoding must be in TIKTOKEN_CACHE_DIR.
    pub config_check: RefCell<Option<CommandResult>>,
    /// Make the next `uv <subcommand>` fail with this stderr.
    pub fail_uv: RefCell<IndexMap<String, String>>,
    /// Called at the start of every download (to block or fail one).
    pub on_download: RefCell<Option<OnDownload>>,
    /// Set to make every PyPI request fail.
    pub pypi_down: Cell<bool>,
}
impl FakeKnowledgeHost {
    /// The deps as they are now.
    pub fn deps(&self) -> KnowledgeInstallerDeps {
        self.deps.borrow().clone()
    }
}

/// A wheel file entry as PyPI's JSON lists it.
pub fn pypi_wheel(version: &str, sha: &str, yanked: bool) -> Value {
    todo!()
}

/// Options of [`fake_knowledge_host`].
#[derive(Clone, Debug)]
pub struct FakeKnowledgeHostOptions {
    pub uv: FakeUvBuild,
    pub model: FakeModel,
    /// The installer's clock; "2026-10-23T12:00:00.000Z" by default.
    pub now: Option<String>,
}

/// The fake host: serves `uv` (from [`make_uv_build`]), the model files and PyPI's myKG index (the pinned 0.4.10 by default), and plays uv and mykg.
pub fn fake_knowledge_host(options: FakeKnowledgeHostOptions) -> Rc<FakeKnowledgeHost> {
    todo!()
}
