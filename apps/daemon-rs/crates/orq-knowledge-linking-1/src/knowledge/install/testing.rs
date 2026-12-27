//! Port of apps/daemon/src/knowledge/install/testing.ts
//!
//! Test support for the Knowledge Graph runtime installer: a uv release tarball built on the spot, a tiny embedding-model fixture, an in-memory
//! network (GitHub release, PyPI, Hugging Face) and a fake process runner that plays uv (python install, venv, pip install), `mykg --help` and the
//! config check by writing (or reading) the files the real ones would. Nothing here touches the network or runs Python.
use super::installer::{CommandOptions, CommandResult, KnowledgeInstallerDeps};
use super::pins::{
    EmbeddingModelFile, EmbeddingModelSpec, MYKG_PINNED_VERSION, MYKG_PINNED_WHEEL_SHA256, PYPI, TiktokenEncodingSpec, UV_VERSION, UvBuild,
    tiktoken_cache_key,
};
use crate::knowledge::linking::mykg_config::MYKG_CONFIG_FILE;
use crate::knowledge::ports::KnowledgeVectorThresholds;
use indexmap::{IndexMap, IndexSet};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::fs::{self, MkdirOptions, WriteFileOptions};
use rt::json::{self, Value};
use rt::process::{ExecFileOptions, exec_file};
use rt::{Env, Error, LocalBoxFuture, Result, crypto, os, path, uri};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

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
    crypto::sha256_hex(bytes)
}

/// A new temporary directory; the caller removes it.
pub async fn temp_root(prefix: &str) -> Result<String> {
    fs::mkdtemp(&path::join(&[&os::tmpdir(), prefix])).await
}

/// What [`make_uv_build`] made.
#[derive(Clone, Debug)]
pub struct FakeUvBuild {
    pub build: UvBuild,
    pub tgz: Vec<u8>,
}

/// A uv release archive (`uv-<target>/uv`, a shell script) under `dir`, and the build that names it. `target`: "x86_64-unknown-linux-gnu" by default.
pub async fn make_uv_build(dir: &str, target: Option<&str>) -> Result<FakeUvBuild> {
    let target = target.unwrap_or("x86_64-unknown-linux-gnu");
    let name = format!("uv-{target}");
    let src = fs::mkdtemp(&path::join(&[dir, "uv-src-"])).await?;
    fs::mkdir(&path::join(&[&src, &name]), MkdirOptions::new()).await?;
    // Shipped without the exec bit: the installer must chmod it.
    let script = "#!/bin/sh\necho uv-fixture\n";
    fs::write_file_with(&path::join(&[&src, &name, "uv"]), script, WriteFileOptions::new().mode(0o644)).await?;
    let file = path::join(&[dir, &format!("{name}-{}.tar.gz", rt::date::now())]);
    exec_file("tar", &["-czf", &file, "-C", &src, &name], ExecFileOptions::default()).await?;
    let tgz = fs::read_file(&file).await?;
    let url = format!("https://github.invalid/astral-sh/uv/releases/download/{UV_VERSION}/{name}.tar.gz");
    let build =
        UvBuild { version: UV_VERSION.to_owned(), target: target.to_owned(), sha256: sha256(&tgz), sha256_url: format!("{url}.sha256"), url };
    Ok(FakeUvBuild { build, tgz })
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
    let id = options.id.unwrap_or("Fixture/mini-model");
    let tag = options.tag.unwrap_or_default();
    let config_tag = if tag.is_empty() { String::new() } else { format!(",\"tag\":\"{tag}\"") };
    let files = IndexMap::from([
        ("config.json".to_owned(), format!("{{\"model_type\":\"bert\"{config_tag}}}\n").into_bytes()),
        ("onnx/model_quantized.onnx".to_owned(), format!("fake-onnx-bytes{tag}").into_bytes()),
    ]);
    let file = |(path, bytes): (&String, &Vec<u8>)| EmbeddingModelFile {
        path: path.clone().into(),
        sha256: sha256(bytes).into(),
        size: bytes.len() as i64,
    };
    let spec = EmbeddingModelSpec {
        id: id.to_owned(),
        revision: crypto::sha1().update(format!("{id}\0{tag}")).digest_hex(),
        dimensions: 384,
        files: files.iter().map(file).collect(),
        base_url: format!("https://hf.invalid/{id}/resolve/rev{tag}/"),
        query_prefix: "query: ".to_owned(),
        passage_prefix: "passage: ".to_owned(),
        max_tokens: 512,
        thresholds: KnowledgeVectorThresholds { minimum: 0.8, good: 0.84, strong: 0.88, duplicate: 0.95 },
    };
    FakeModel { spec, files }
}

/// What [`make_encodings`] made: the files by URL.
#[derive(Clone, Debug)]
pub struct FakeEncodings {
    pub specs: Vec<TiktokenEncodingSpec>,
    pub files: IndexMap<String, Vec<u8>>,
}

/// A one-encoding tiktoken fixture (its URL is served by the fake host).
pub fn make_encodings() -> FakeEncodings {
    let bytes = b"IQ== 0\nIg== 1\n".to_vec();
    let url = "https://blob.invalid/encodings/cl100k_base.tiktoken";
    let spec = TiktokenEncodingSpec { name: "cl100k_base".into(), url: url.into(), sha256: sha256(&bytes).into(), size: bytes.len() as i64 };
    FakeEncodings { specs: vec![spec], files: IndexMap::from([(url.to_owned(), bytes)]) }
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

    /// The config check, played: what the real script would find wrong first.
    async fn check_config(&self, args: &[String], options: &CommandOptions) -> Result<CommandResult> {
        let fail = |stderr: String| Ok(failed(1, format!("Traceback (most recent call last):\n{stderr}\n")));
        if args.first().is_none_or(|arg| arg != "-I") || args.get(1).is_none_or(|arg| arg != "-c") {
            return fail("error: not the config check".to_owned());
        }
        let profile = args.get(3).map_or("", String::as_str);
        let cache = options.env.get("TIKTOKEN_CACHE_DIR").map_or("/nonexistent", String::as_str);
        let encodings = self.encodings.borrow().clone();
        for encoding in encodings {
            let cached = fs::read_file(&path::join(&[cache, &tiktoken_cache_key(&encoding.url)])).await;
            if !cached.is_ok_and(|cached| sha256(cached) == encoding.sha256) {
                return fail(format!("RuntimeError: tiktoken tried to download {}: it is not in the runtime's cache", encoding.url));
            }
        }
        let config = path::join(&[&options.cwd, MYKG_CONFIG_FILE]);
        let Ok(text) = fs::read_file_to_string(&config).await else {
            return fail("FileNotFoundError: mykg_config.yaml not found.".to_owned());
        };
        let doc = yaml_js::parse_json(&text, &yaml_js::Options::default())?;
        let selected = json::get_str(&doc, &["profile"]);
        if selected != Some(profile) {
            return fail(format!("SystemExit: the config selects profile '{}', not '{profile}'", selected.unwrap_or("undefined")));
        }
        let Some(found) = json::get(&doc, &["profiles", profile]).filter(|found| json::truthy(found)) else {
            return fail(format!("KeyError: \"Profile '{profile}' not found in mykg_config.yaml.\""));
        };
        let report =
            json!({ "config": config, "profile": profile, "provider": found.get("provider"), "adapter": "AgentAdapter", "encoding": "cl100k_base" });
        Ok(CommandResult { exit_code: Some(0), stdout: format!("{}\n", json::stringify(&report)), ..Default::default() })
    }

    async fn run(&self, command: String, args: Vec<String>, options: CommandOptions) -> Result<CommandResult> {
        let call = FakeRunCall { command: command.clone(), args: args.clone(), env: options.env.clone(), cwd: options.cwd.clone() };
        self.calls.borrow_mut().run.push(call);
        if command.ends_with("/uv") {
            return self.uv(&args, &options).await;
        }
        if command.ends_with("/bin/mykg") {
            return Ok(self.smoke.borrow().clone());
        }
        if command.ends_with("/bin/python") {
            let answer = self.config_check.borrow().clone();
            return match answer {
                Some(answer) => Ok(answer),
                None => self.check_config(&args, &options).await,
            };
        }
        Ok(CommandResult { spawn_error: Some("ENOENT".to_owned()), ..Default::default() })
    }

    async fn uv(&self, args: &[String], options: &CommandOptions) -> Result<CommandResult> {
        let ok = CommandResult { exit_code: Some(0), ..Default::default() };
        let executable = WriteFileOptions::new().mode(0o755);
        let sub = args.first().map_or("", String::as_str);
        let failure = self.fail_uv.borrow_mut().shift_remove(sub);
        if let Some(failure) = failure {
            return Ok(failed(2, format!("error: {failure}\n")));
        }
        match sub {
            "python" => {
                let install_dir = options.env.get("UV_PYTHON_INSTALL_DIR").map_or("", String::as_str);
                let bin = path::join(&[install_dir, "cpython-3.12.12-fixture", "bin"]);
                fs::mkdir(&bin, MkdirOptions::RECURSIVE).await?;
                fs::write_file_with(&path::join(&[&bin, "python3.12"]), "#!/bin/sh\n", executable).await?;
                Ok(ok)
            }
            "venv" => {
                let venv = args.last().map_or("", String::as_str);
                fs::mkdir(&path::join(&[venv, "bin"]), MkdirOptions::RECURSIVE).await?;
                fs::mkdir(&path::join(&[venv, "lib", "python3.12", "site-packages"]), MkdirOptions::RECURSIVE).await?;
                fs::write_file_with(&path::join(&[venv, "bin", "python"]), "#!/bin/sh\n", executable).await?;
                fs::write_file(&path::join(&[venv, "pyvenv.cfg"]), "relocatable = true\n").await?;
                Ok(ok)
            }
            "pip" => {
                let python = args.iter().skip_while(|arg| *arg != "--python").nth(1).map_or("", String::as_str);
                let venv = path::dirname(&path::dirname(python));
                let prompts = path::join(&[&venv, "lib", "python3.12", "site-packages", "mykg", "prompts"]);
                for file in MYKG_0_4_PROMPT_FILES {
                    if self.omit_prompts.borrow().contains(*file) {
                        continue;
                    }
                    let prompt = path::join(&[&prompts, file]);
                    fs::mkdir(&path::dirname(&prompt), MkdirOptions::RECURSIVE).await?;
                    fs::write_file(&prompt, format!("UPSTREAM {file}\n")).await?;
                }
                fs::write_file_with(&path::join(&[&venv, "bin", "mykg"]), "#!/bin/sh\n", executable).await?;
                Ok(ok)
            }
            _ => Ok(failed(2, format!("error: unknown uv command {sub}\n"))),
        }
    }

    fn fetch_json(&self, url: &str) -> Result<Value> {
        self.calls.borrow_mut().json.push(url.to_owned());
        if self.pypi_down.get() {
            return Err(Error::new(format!("HTTP 503 from {url}")));
        }
        let pypi = self.pypi.borrow();
        if url == format!("{PYPI}/mykg/json") {
            return Ok(json!({ "info": { "name": "mykg" }, "releases": *pypi }));
        }
        let not_found = || Error::new(format!("HTTP 404 from {url}"));
        let version = url.strip_prefix(&format!("{PYPI}/mykg/")).and_then(|rest| rest.strip_suffix("/json"));
        let version = uri::decode_uri_component(version.filter(|version| !version.contains('/')).ok_or_else(not_found)?)?;
        let files = pypi.get(&version).ok_or_else(not_found)?;
        Ok(json!({ "info": { "name": "mykg", "version": version }, "urls": files }))
    }

    fn fetch_text(&self, url: &str) -> Result<String> {
        self.calls.borrow_mut().texts.push(url.to_owned());
        self.texts.borrow().get(url).cloned().ok_or_else(|| Error::new(format!("HTTP 404 from {url}")))
    }

    async fn download(&self, url: String, dest: String, signal: AbortSignal) -> Result<()> {
        self.calls.borrow_mut().downloads.push(url.clone());
        let on_download = self.on_download.borrow().clone();
        if let Some(on_download) = on_download {
            on_download(url.clone(), signal).await?;
        }
        let bytes = self.downloads.borrow().get(&url).cloned().ok_or_else(|| Error::new(format!("HTTP 404 from {url}")))?;
        fs::write_file(&dest, bytes).await
    }
}

/// A wheel file entry as PyPI's JSON lists it.
pub fn pypi_wheel(version: &str, sha: &str, yanked: bool) -> Value {
    json!({
        "filename": format!("mykg-{version}-py3-none-any.whl"),
        "packagetype": "bdist_wheel",
        "yanked": yanked,
        "digests": { "sha256": sha },
    })
}

fn failed(exit_code: i64, stderr: String) -> CommandResult {
    CommandResult { exit_code: Some(exit_code), stderr, ..Default::default() }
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
/// Its `deps` fail once the host is dropped.
pub fn fake_knowledge_host(options: FakeKnowledgeHostOptions) -> Rc<FakeKnowledgeHost> {
    let FakeUvBuild { build, tgz } = options.uv;
    let FakeEncodings { specs: encodings, files: encoding_files } = make_encodings();
    let FakeModel { spec: model, files: model_files } = options.model;
    let mut downloads = IndexMap::from([(build.url, tgz)]);
    downloads.extend(model_files.into_iter().map(|(path, bytes)| (model.file_url(&path), bytes)));
    downloads.extend(encoding_files);
    let texts = IndexMap::from([(build.sha256_url, format!("{}  uv-{}.tar.gz\n", build.sha256, build.target))]);
    let pinned = pypi_wheel(MYKG_PINNED_VERSION, MYKG_PINNED_WHEEL_SHA256, false);
    let help = "Usage: mykg [OPTIONS] COMMAND [ARGS]...\n\nCommands:\n  extract-graph\n  query\n";
    let now = options.now.unwrap_or_else(|| "2026-10-23T12:00:00.000Z".to_owned());
    Rc::new_cyclic(|host| FakeKnowledgeHost {
        deps: RefCell::new(deps_of(host, now)),
        downloads: RefCell::new(downloads),
        texts: RefCell::new(texts),
        pypi: RefCell::new(IndexMap::from([(MYKG_PINNED_VERSION.to_owned(), vec![pinned])])),
        calls: RefCell::default(),
        omit_prompts: RefCell::default(),
        smoke: RefCell::new(CommandResult { exit_code: Some(0), stdout: help.to_owned(), ..Default::default() }),
        encodings: RefCell::new(encodings),
        config_check: RefCell::default(),
        fail_uv: RefCell::default(),
        on_download: RefCell::default(),
        pypi_down: Cell::new(false),
    })
}

fn deps_of(host: &Weak<FakeKnowledgeHost>, now: String) -> KnowledgeInstallerDeps {
    let alive = |host: &Weak<FakeKnowledgeHost>| host.upgrade().ok_or_else(|| Error::new("the fake host is gone"));
    let (json, text, download, run) = (host.clone(), host.clone(), host.clone(), host.clone());
    KnowledgeInstallerDeps {
        fetch_json: Rc::new(move |url, _signal| {
            let host = alive(&json);
            Box::pin(async move { host?.fetch_json(&url) })
        }),
        fetch_text: Rc::new(move |url, _signal| {
            let host = alive(&text);
            Box::pin(async move { host?.fetch_text(&url) })
        }),
        download: Rc::new(move |url, dest, signal| {
            let host = alive(&download);
            Box::pin(async move { host?.download(url, dest, signal).await })
        }),
        run: Rc::new(move |command, args, options| {
            let host = alive(&run);
            Box::pin(async move { host?.run(command, args, options).await })
        }),
        now: Rc::new(move || Date::parse(&now)),
    }
}
