//! Port of apps/daemon/src/knowledge/install/installer.test.ts
//!
//! The runtime installer over a temp runtime dir, an in-memory network (uv's GitHub release, PyPI, the model files) and a fake uv/mykg runner
//! (`testing.rs`): staging, verification, the prompt overlay, tiktoken's encodings, the smoke test (with the generated config), the atomic rename, and
//! that no child sees the daemon's env or HOME.
use super::*;
use crate::knowledge::install::overlay::overlay_files;
use crate::knowledge::install::pins::{UV_BUILDS, uv_build_for};
use crate::knowledge::install::testing::{
    FakeKnowledgeHost, FakeKnowledgeHostOptions, FakeModel, FakeModelOptions, FakeUvBuild, fake_knowledge_host, make_model, make_uv_build, pypi_wheel,
    sha256,
};
use crate::knowledge::linking::mykg_config::{MYKG_CONFIG_FILE, MYKG_TIKTOKEN_ENCODING, build_mykg_config};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::HostLibc;
use rt::abort::AbortController;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;

const PINNED_AT: &str = "2026-10-23T12:00:00.000Z";
const NOTHING: [&str; 0] = [];

fn release(version: &str, sha: &str) -> MykgRelease {
    MykgRelease { version: version.to_owned(), wheel_sha256: sha.to_owned() }
}
fn pinned() -> MykgRelease {
    release(MYKG_PINNED_VERSION, MYKG_PINNED_WHEEL_SHA256)
}
fn newer_sha() -> String {
    "a".repeat(64)
}
fn daemon_env() -> Env {
    [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/home/daemon-user"),
        ("ORQUESTER_HTTP_PASSWORD", "hunter2"),
        ("ANTHROPIC_API_KEY", "sk-ant-secret"),
        ("HTTPS_PROXY", "http://proxy.invalid:3128"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .into()
}

struct Harness {
    root: TempDir,
    runtime_dir: String,
    host: Rc<FakeKnowledgeHost>,
    uv: FakeUvBuild,
    model: FakeModel,
}
async fn harness() -> Harness {
    let root = temp_dir("orq-kg-installer-");
    let runtime_dir = root.join("appdir/daemon/plugins/knowledge-graph/runtime");
    let uv = make_uv_build(root.path(), None).await.unwrap();
    let model = make_model(FakeModelOptions::default());
    let host = fake_knowledge_host(FakeKnowledgeHostOptions { uv: uv.clone(), model: model.clone(), now: None });
    Harness { root, runtime_dir, host, uv, model }
}
impl Harness {
    fn options(&self, model: &EmbeddingModelSpec, env: Env, signal: AbortSignal) -> InstallKnowledgeRuntimeOptions {
        InstallKnowledgeRuntimeOptions {
            uv: self.uv.build.clone(),
            env,
            signal,
            model: Some(model.clone()),
            encodings: Some(self.encodings()),
            ..Default::default()
        }
    }
    async fn install_with(&self, release: &MykgRelease, signal: AbortSignal) -> Result<PluginInstalledVersion> {
        let options = self.options(&self.model.spec, daemon_env(), signal);
        install_knowledge_runtime(&self.runtime_dir, release, &self.host.deps(), options).await
    }
    async fn install(&self) -> Result<PluginInstalledVersion> {
        self.install_with(&pinned(), AbortSignal::never()).await
    }
    async fn install_model(&self, signal: AbortSignal) -> Result<PluginInstalledVersion> {
        let options = InstallKnowledgeModelOptions { signal, model: Some(self.model.spec.clone()) };
        install_knowledge_model(&self.runtime_dir, &pinned(), &self.host.deps(), options).await
    }
    fn encodings(&self) -> Vec<TiktokenEncodingSpec> {
        self.host.encodings.borrow().clone()
    }
    fn serve(&self, url: &str, bytes: impl AsRef<[u8]>) {
        self.host.downloads.borrow_mut().insert(url.to_owned(), bytes.as_ref().to_vec());
    }
    fn version_dir(&self) -> String {
        knowledge_version_dir(&self.runtime_dir, MYKG_PINNED_VERSION)
    }
    fn versions(&self) -> Vec<String> {
        listing(&knowledge_versions_dir(&self.runtime_dir))
    }
    fn staged(&self) -> Vec<String> {
        listing(&knowledge_staging_dir(&self.runtime_dir))
    }
}

#[track_caller]
fn fails_at<T: std::fmt::Debug>(result: Result<T>, step: KnowledgeInstallStep, message: &str) {
    let error = result.unwrap_err();
    let error = error.downcast_ref::<KnowledgeInstallError>().unwrap_or_else(|| panic!("expected a KnowledgeInstallError, got {error}"));
    assert_eq!(error.step, step, "{}", error.message);
    assert!(error.message.contains(message), "{}", error.message);
}

/// `name==version[ ; marker]` of every requirement in a hashed lock (hashes and comments dropped).
fn parse_lock_versions(lock: &str) -> Vec<String> {
    let unmarked = lock.lines().filter(|line| !line.starts_with([' ', '\t', '#']));
    let lines = unmarked.map(|line| str16::trim(&re!(r"\\\s*$").replace(line, "")).to_owned());
    lines.filter(|line| re!(r"^[A-Za-z0-9._-]+==[^\s;]+").test(line)).collect()
}

fn listing(dir: &str) -> Vec<String> {
    let mut names = fs::sync::readdir(dir).unwrap_or_default();
    names.sort();
    names
}
fn read(parts: &[&str]) -> Vec<u8> {
    fs::sync::read_file(&path::join(parts)).unwrap()
}
fn read_text(parts: &[&str]) -> String {
    String::from_utf8(read(parts)).unwrap()
}
fn shipped_lock() -> String {
    let (_, file) = MYKG_LOCKS.iter().find(|(version, _)| *version == MYKG_PINNED_VERSION).unwrap();
    read_text(&[&MYKG_LOCKS_DIR, file])
}

/// the pinned release installs from the hashed lock into versions/<v>/ with the overlay, the model and a manifest
#[rt::test]
async fn the_pinned_release_installs() {
    let h = harness().await;
    let installed = h.install().await.unwrap();
    let expected = PluginInstalledVersion {
        version: MYKG_PINNED_VERSION.to_owned(),
        integrity: format!("sha256:{MYKG_PINNED_WHEEL_SHA256}"),
        installed_at: PINNED_AT.to_owned(),
        ..Default::default()
    };
    assert_eq!(installed, expected);

    let runtime = knowledge_runtime_of(&h.runtime_dir, MYKG_PINNED_VERSION, Some(&h.model.spec), true);
    let version_dir = h.version_dir();
    assert_eq!(runtime.mykg_bin, path::join(&[&version_dir, "venv", "bin", "mykg"]));
    assert_eq!(runtime.embedding_model_dir, path::join(&[&version_dir, "models"]));
    assert_eq!(runtime.embedding_dimensions, 384);
    // The model sits where a transformers.js localModelPath expects it.
    for (path, bytes) in &h.model.files {
        assert_eq!(read(&[&runtime.embedding_model_dir, "Fixture", "mini-model", path]), *bytes);
    }
    // Every overlay file replaced the package's; the others are untouched.
    let prompts = path::join(&[&version_dir, "venv", "lib", "python3.12", "site-packages", "mykg", "prompts"]);
    let overlaid = overlay_files("0.4", None).await.unwrap();
    for file in &overlaid {
        assert_eq!(read(&[&prompts, file]), read(&[&MYKG_PROMPTS_ROOT, "0.4", file]), "{file}");
    }
    assert_eq!(read_text(&[&prompts, "feedback", "user_template.txt"]), "UPSTREAM feedback/user_template.txt\n");
    // tiktoken's encodings sit in the runtime's cache under tiktoken's own names.
    assert_eq!(runtime.tiktoken_cache_dir, path::join(&[&version_dir, "tiktoken"]));
    let encoding = &h.encodings()[0];
    let key = tiktoken_cache_key(&encoding.url);
    assert_eq!(listing(&runtime.tiktoken_cache_dir), [key.clone()]);
    assert_eq!(sha256(read(&[&runtime.tiktoken_cache_dir, &key])), encoding.sha256);

    let manifest = read_knowledge_manifest(&version_dir).await.unwrap();
    assert_eq!(manifest.mykg_version, MYKG_PINNED_VERSION);
    assert_eq!(manifest.uv_version, h.uv.build.version);
    assert_eq!(manifest.overlay.digest, overlay_digest("0.4", None).await.unwrap());
    assert_eq!(manifest.overlay.files, overlaid);
    assert_eq!(manifest.embedding_model.revision, h.model.spec.revision);
    assert_eq!(manifest.tiktoken_encodings, Some(vec!["cl100k_base".to_owned()]));
    let ready = KnowledgeReadyOptions { model: Some(h.model.spec.clone()), ..Default::default() };
    assert!(knowledge_runtime_ready(&h.runtime_dir, MYKG_PINNED_VERSION, &ready).await);

    // The steps, in order: python, venv, pip from the shipped lock with every hash, then the smoke test: `mykg --help` and the config check.
    let runs = h.host.calls.borrow().run.clone();
    let steps: Vec<_> = runs.iter().map(|call| (path::basename(&call.command), call.args[0].as_str())).collect();
    let expected = [("uv", "python"), ("uv", "venv"), ("uv", "pip"), ("mykg", "--help"), ("python", "-I")];
    assert_eq!(steps, expected.map(|(command, arg)| (command.to_owned(), arg)));
    // The config check: the venv's python, isolated, on linking's generated config in a dir of its own, the profile it must select, and the staged
    // tiktoken cache (which became versions/<v>/tiktoken).
    let check = &runs[4];
    assert_eq!(check.args[..4], ["-I", "-c", MYKG_CONFIG_CHECK, MYKG_PROFILE]);
    assert!(check.cwd.starts_with(&knowledge_staging_dir(&h.runtime_dir)));
    assert_eq!(check.args[4], path::join(&[&check.cwd, "intermediate"]));
    assert!(check.env["TIKTOKEN_CACHE_DIR"].ends_with("/runtime/tiktoken"));
    assert_eq!(runs[3].env["TIKTOKEN_CACHE_DIR"], check.env["TIKTOKEN_CACHE_DIR"]);
    assert_eq!(runs[0].args, ["python", "install", "3.12", "--no-bin"]);
    assert!(runs[1].args.iter().any(|arg| arg == "--relocatable"));
    let pip: Vec<_> = runs[2].args.iter().map(String::as_str).skip_while(|arg| *arg != "--no-build").collect();
    assert_eq!(pip, ["--no-build", "--require-hashes", "-r", &path::join(&[&MYKG_LOCKS_DIR, "mykg-0.4.10.txt"])]);

    // Nothing of the daemon's env but PATH and proxy settings; HOME and every uv dir inside the runtime dir.
    for call in &runs {
        for value in call.args.iter().chain(call.env.values()) {
            assert!(!value.contains("hunter2") && !value.contains("sk-ant"), "{} leaks a secret", call.args[0]);
        }
        assert!(!call.env.contains_key("ORQUESTER_HTTP_PASSWORD"));
        assert!(!call.env.contains_key("ANTHROPIC_API_KEY"));
        assert_eq!(call.env["HOME"], knowledge_home_dir(&h.runtime_dir));
        assert_eq!(call.env["HTTPS_PROXY"], daemon_env()["HTTPS_PROXY"]);
    }
    let uv_env = &runs[0].env;
    assert_eq!(uv_env["UV_PYTHON_INSTALL_DIR"], knowledge_python_dir(&h.runtime_dir));
    for key in ["UV_CACHE_DIR", "UV_TOOL_DIR", "UV_PYTHON_BIN_DIR", "XDG_CONFIG_HOME", "TMPDIR"] {
        assert!(uv_env[key].starts_with(&h.runtime_dir), "{key} stays inside the runtime dir");
    }
    assert_eq!(uv_env["UV_NO_CONFIG"], "1");
    assert_eq!(uv_env["UV_PYTHON_PREFERENCE"], "only-managed");

    // The pinned release needed no PyPI lookup; the staging dir is empty again.
    assert_eq!(h.host.calls.borrow().json, NOTHING);
    assert_eq!(h.staged(), NOTHING);
    assert_eq!(h.versions(), [MYKG_PINNED_VERSION]);
}

/// a newer patch installs its wheel by sha256; every other package by the pinned lock's hashes
#[rt::test]
async fn a_newer_patch_installs_by_hash() {
    let h = harness().await;
    let seen: Rc<RefCell<(Vec<String>, String, String)>> = Rc::default();
    let (run, pip) = (h.host.deps().run, seen.clone());
    h.host.deps.borrow_mut().run = Rc::new(move |command, args, options| {
        if args[0] == "pip" {
            let after = |flag: &str| read_text(&[args.iter().skip_while(|arg| *arg != flag).nth(1).unwrap()]);
            pip.replace((args.clone(), after("-r"), after("-c")));
        }
        run(command, args, options)
    });
    let installed = h.install_with(&release("0.4.11", &newer_sha()), AbortSignal::never()).await.unwrap();
    assert_eq!(installed.version, "0.4.11");
    assert_eq!(installed.integrity, format!("sha256:{}", newer_sha()));
    // uv takes hashes from constraints; --require-hashes refuses any package without one (a dependency the patch added), --no-build any sdist build
    // (its build deps carry no hash).
    let (pip, requirements, constraints) = seen.take();
    assert!(pip.iter().any(|arg| arg == "--require-hashes"), "every package is hash-checked");
    assert!(pip.iter().any(|arg| arg == "--no-build"), "nothing is built from source");
    assert_eq!(requirements, format!("mykg==0.4.11 --hash=sha256:{}\n", newer_sha()));
    assert!(!constraints.contains("mykg=="), "the pinned myKG is not a constraint");
    assert!(!constraints.contains(MYKG_PINNED_WHEEL_SHA256), "nor its hashes");
    let lock = shipped_lock();
    for name in ["anthropic", "cryptography", "pywin32", "uv"] {
        let block = Regex::new(&format!(r"^{name}==[^\n]*(?:\n[ \t]+[^\n]*)*"), "m").unwrap();
        let want = block.exec(&lock).unwrap().text();
        assert!(want.contains("--hash=sha256:"), "{name} is hashed in the lock");
        assert_eq!(block.exec(&constraints).map(|found| found.text()), Some(want), "{name} keeps its version, marker and hashes");
    }
    let mut locked = parse_lock_versions(&lock);
    locked.retain(|line| !line.starts_with("mykg=="));
    assert_eq!(parse_lock_versions(&constraints), locked, "every other locked package is a constraint");
    assert_eq!(h.versions(), ["0.4.11"]);
}

/// tar unpacks uv with the runtime's env too, not the daemon's
#[rt::test]
async fn tar_runs_with_the_runtime_env() {
    let h = harness().await;
    // A `tar` first on the daemon's PATH that records its env, then runs the real one.
    let seen = h.root.join("tar-env.txt");
    let real_tar = exec_file("sh", &["-c", "command -v tar"], ExecFileOptions::default()).await.unwrap().stdout;
    let tar = h.root.write("bin/tar", format!("#!/bin/sh\nenv > '{seen}'\nexec '{}' \"$@\"\n", str16::trim(&real_tar)));
    fs::chmod(&tar, 0o755).await.unwrap();
    let mut env = daemon_env();
    env.insert("PATH".to_owned(), format!("{}:/usr/bin:/bin", h.root.join("bin")));
    let options = h.options(&h.model.spec, env, AbortSignal::never());
    install_knowledge_runtime(&h.runtime_dir, &pinned(), &h.host.deps(), options).await.unwrap();
    let env = fs::read_file_to_string(&seen).await.unwrap_or_default();
    let home = format!("HOME={}", knowledge_home_dir(&h.runtime_dir));
    assert!(env.lines().any(|line| line == home), "tar ran with the runtime's HOME: {env}");
    assert!(!env.contains("hunter2") && !env.contains("sk-ant"), "tar saw a daemon secret");
}

/// uv must match both Orquester's pin and the release's published sha256
#[rt::test]
async fn uv_matches_the_pin_and_the_published_hash() {
    let h = harness().await;
    let build = &h.uv.build;
    let publish = |sha: &str| h.host.texts.borrow_mut().insert(build.sha256_url.clone(), format!("{sha}  uv.tar.gz\n"));
    publish(&"0".repeat(64));
    fails_at(h.install().await, KnowledgeInstallStep::Integrity, "published sha256");

    publish(&build.sha256);
    h.serve(&build.url, "tampered");
    fails_at(h.install().await, KnowledgeInstallStep::Integrity, "does not match its sha256");
    assert_eq!(h.host.calls.borrow().run, [], "nothing ran");
    assert_eq!(h.versions(), NOTHING);
    assert_eq!(h.staged(), NOTHING);
}

/// a myKG that renamed a prompt fails the install at the overlay, before anything is copied
#[rt::test]
async fn a_renamed_prompt_fails_at_the_overlay() {
    let h = harness().await;
    h.host.omit_prompts.borrow_mut().insert("pass2/system.txt".to_owned());
    fails_at(h.install().await, KnowledgeInstallStep::Overlay, "no prompts/pass2/system.txt");
    assert_eq!(h.versions(), NOTHING);
    assert!(!h.host.calls.borrow().run.iter().any(|call| call.args[0] == "--help"), "no smoke test after a failed overlay");
}

/// each failing step is named and leaves versions/ as it was
#[rt::test]
async fn each_failing_step_is_named() {
    let h = harness().await;
    h.install().await.unwrap();
    let before = read_knowledge_manifest(&h.version_dir()).await;
    assert!(before.is_some());

    let fail_uv = |sub: &str, stderr: &str| h.host.fail_uv.borrow_mut().insert(sub.to_owned(), stderr.to_owned());
    let smoke = |exit_code, stdout: &str, stderr: &str| {
        let answer = CommandResult { exit_code: Some(exit_code), stdout: stdout.to_owned(), stderr: stderr.to_owned(), ..Default::default() };
        h.host.smoke.replace(answer);
    };
    fail_uv("python", "no download for cpython-3.12");
    fails_at(h.install().await, KnowledgeInstallStep::Python, "uv python exited with code 2: error: no download");
    let run = h.host.deps().run;
    let blocked = run.clone();
    h.host.deps.borrow_mut().run = Rc::new(move |command, args, options| {
        // A file in the way of the build dir.
        if args[0] == "python" {
            fs::sync::write_file(&path::join(&[&options.cwd, "runtime"]), "x").unwrap();
        }
        blocked(command, args, options)
    });
    fails_at(h.install().await, KnowledgeInstallStep::Venv, "EEXIST");
    h.host.deps.borrow_mut().run = run;
    fail_uv("pip", "hash mismatch for anthropic");
    fails_at(h.install().await, KnowledgeInstallStep::Packages, "hash mismatch");
    smoke(1, "", "ImportError: no module named mcp\n");
    fails_at(h.install().await, KnowledgeInstallStep::SmokeTest, "mykg --help exited with code 1: ImportError");
    smoke(0, "Usage: mykg\n", "");
    fails_at(h.install().await, KnowledgeInstallStep::SmokeTest, "no extract-graph");
    smoke(0, "extract-graph\n", "");
    let url = h.encodings()[0].url.to_string();
    let bytes = h.host.downloads.borrow()[&url].clone();
    h.serve(&url, "tampered");
    fails_at(h.install().await, KnowledgeInstallStep::Tiktoken, "cl100k_base encoding does not match its sha256");
    h.serve(&url, bytes);
    h.serve(&h.model.spec.file_url("onnx/model_quantized.onnx"), "other bytes");
    fails_at(h.install().await, KnowledgeInstallStep::Model, "model_quantized.onnx does not match its sha256");
    h.host.downloads.borrow_mut().shift_remove(&h.model.spec.file_url("config.json"));
    fails_at(h.install().await, KnowledgeInstallStep::Model, "HTTP 404");

    assert_eq!(read_knowledge_manifest(&h.version_dir()).await, before);
    assert_eq!(h.staged(), NOTHING);
}

/// a myKG that rejects the generated config fails the install at the smoke test, naming why
#[rt::test]
async fn a_rejected_config_fails_the_smoke_test() {
    let h = harness().await;
    h.host.config_check.replace(Some(CommandResult {
        exit_code: Some(1),
        stderr: "Traceback (most recent call last):\n  File \"<string>\", line 9, in <module>\nKeyError: 'per_file_token_target'\n".to_owned(),
        ..Default::default()
    }));
    let error = h.install_with(&release("0.4.11", &newer_sha()), AbortSignal::never()).await.unwrap_err();
    let message = error.message();
    assert!(message.starts_with("myKG 0.4.11 rejected the generated config (profile agent-claude-code): "), "{message}");
    assert!(message.ends_with("KeyError: 'per_file_token_target'"), "{message}");
    assert!(!message.contains('\n'), "one line: {message}");
    fails_at::<()>(Err(error), KnowledgeInstallStep::SmokeTest, "");
    // Exit 0 without the report is no pass either.
    h.host.config_check.replace(Some(CommandResult { exit_code: Some(0), ..Default::default() }));
    fails_at(h.install().await, KnowledgeInstallStep::SmokeTest, "rejected the generated config");
    h.host.config_check.replace(Some(CommandResult { timed_out: true, ..Default::default() }));
    fails_at(h.install().await, KnowledgeInstallStep::SmokeTest, "the config check did not finish");
    assert_eq!(h.versions(), NOTHING);
    let calls = h.host.calls.borrow().downloads.clone();
    assert!(!calls.iter().any(|url| url.starts_with("https://hf.invalid/")), "no model download after a failed smoke test");
    assert_eq!(h.staged(), NOTHING);
}

/// the config check refuses a tokenizer download before its downloader runs
#[rt::test]
async fn the_config_check_refuses_a_download() {
    // These dependency shims leave the downloader enabled. The shipped script must replace it.
    let dependencies = r#"
import sys, types

def module(name):
    value = types.ModuleType(name)
    sys.modules[name] = value
    return value

tiktoken = module("tiktoken")
tiktoken.load = module("tiktoken.load")
def download(path):
    print("DOWNLOADER_USED", flush=True)
    return b"downloaded"
tiktoken.load.read_file = download
class Encoding:
    name = "fixture"
    def encode(self, text):
        print("ENCODING_REQUESTED", flush=True)
        tiktoken.load.read_file("https://fixture.invalid/encoding")
tiktoken.get_encoding = lambda name: Encoding()
mykg = module("mykg")
mykg.config = module("mykg.config")
mykg.config.RAW = {"profile": "fixture", "provider": "agent"}
mykg.config.CONFIG_PATH = "mykg_config.yaml"
mykg.config.CHUNK_TIKTOKEN_ENCODING = "fixture"
module("mykg.pipeline")
module("mykg.llm")
module("mykg.llm.config").load_adapter = lambda **kwargs: object()
sys.argv = ["check", "fixture", "/unused"]
"#;
    let script = format!("{dependencies}\nexec({})", json::quote(MYKG_CONFIG_CHECK));
    let error = exec_file("python3", &["-I", "-c", &script], ExecFileOptions::default()).await.unwrap_err();
    if error.code() == Some("ENOENT") {
        return; // python3 is not installed; the runtime ships its own Python
    }
    let failed = error.downcast_ref::<ExecException>().unwrap();
    assert!(failed.stdout.contains("ENCODING_REQUESTED"), "the check reached the tokenizer: {}", failed.stderr);
    assert!(!failed.stdout.contains("DOWNLOADER_USED"), "the script must refuse before the network loader runs");
    assert!(failed.stderr.contains("https://fixture.invalid/encoding"), "the failure identifies the missing encoding: {}", failed.stderr);
}

/// the pinned encodings are the one the generated config loads, under tiktoken's cache names
#[test]
fn the_pinned_encodings() {
    let config = build_mykg_config(&MykgConfigOptions { concurrency: 4, model: None });
    assert_eq!(config["profiles"][MYKG_PROFILE]["pipeline"]["chunking"]["tiktoken_encoding"], MYKG_TIKTOKEN_ENCODING);
    let [cl100k] = TIKTOKEN_ENCODINGS else { panic!("{TIKTOKEN_ENCODINGS:?}") };
    assert_eq!(cl100k.name, MYKG_TIKTOKEN_ENCODING);
    // tiktoken 0.13.0: the URL and expected_hash in tiktoken_ext/openai_public.py; the cache key is sha1(url).
    assert_eq!(cl100k.url, "https://openaipublic.blob.core.windows.net/encodings/cl100k_base.tiktoken");
    assert_eq!(cl100k.sha256, "223921b76ee99bde995b7ff738513eef100fb51d18c93597a113bcffe865b2a7");
    assert_eq!(tiktoken_cache_key(&cl100k.url), "9b5ad71b2ce5302211f9c61530b329a4922fc6a4");
    assert_eq!(MYKG_CONFIG_FILE, "mykg_config.yaml");
}

/// a leftover dir of the same version is replaced; a cancelled install leaves nothing
#[rt::test]
async fn a_leftover_is_replaced_and_a_cancelled_install_leaves_nothing() {
    let h = harness().await;
    let target = h.version_dir();
    let stale = path::join(&[&target, "stale"]);
    fs::mkdir(&target, MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&stale, "x").await.unwrap();
    h.install().await.unwrap();
    assert!(!fs::exists(&stale).await);
    assert!(read_knowledge_manifest(&target).await.is_some());

    let abort = Rc::new(AbortController::new());
    let aborting = abort.clone();
    h.host.on_download.replace(Some(Rc::new(move |_url, signal| {
        let abort = aborting.clone();
        Box::pin(async move {
            abort.abort();
            signal.throw_if_aborted()
        })
    })));
    fails_at(h.install_with(&release("0.4.11", &newer_sha()), abort.signal()).await, KnowledgeInstallStep::Download, "cancelled");
    assert_eq!(h.versions(), [MYKG_PINNED_VERSION]);
    assert_eq!(h.staged(), NOTHING);
}

/// an invalid release is refused before anything is downloaded
#[rt::test]
async fn an_invalid_release_is_refused() {
    let h = harness().await;
    let sha = newer_sha();
    for (version, sha, message) in [
        ("0.5.0", sha.as_str(), "invalid myKG version"),
        ("../0.4.11", &sha, "invalid myKG version"),
        ("0.4.11", "nope", "sha256"),
    ] {
        fails_at(h.install_with(&release(version, sha), AbortSignal::never()).await, KnowledgeInstallStep::Install, message);
    }
    assert_eq!(h.host.calls.borrow().downloads, NOTHING);
}

/// readiness: the manifest, the entry points, every model file, and (when asked) the shipped overlay and encodings
#[rt::test]
async fn readiness() {
    let h = harness().await;
    let ready = async |overlay_digest_now: Option<String>, encodings: Option<Vec<TiktokenEncodingSpec>>| {
        let options = KnowledgeReadyOptions { overlay_digest_now, encodings, model: Some(h.model.spec.clone()) };
        knowledge_runtime_ready(&h.runtime_dir, MYKG_PINNED_VERSION, &options).await
    };
    assert!(!ready(None, None).await, "nothing installed");
    h.install().await.unwrap();
    assert!(ready(overlay_digest("0.4", None).await.ok(), None).await);
    assert!(!ready(Some("f".repeat(64)), None).await, "installed with another overlay");
    assert!(!knowledge_runtime_ready(&h.runtime_dir, MYKG_PINNED_VERSION, &KnowledgeReadyOptions::default()).await, "another model pin");
    let runtime = knowledge_runtime_of(&h.runtime_dir, MYKG_PINNED_VERSION, Some(&h.model.spec), true);
    assert!(ready(None, Some(h.encodings())).await);
    fs::unlink(&path::join(&[&runtime.tiktoken_cache_dir, &tiktoken_cache_key(&h.encodings()[0].url)])).await.unwrap();
    assert!(!ready(None, Some(h.encodings())).await, "an encoding is gone");
    assert!(ready(None, None).await, "it still runs without one (tiktoken would fetch it)");
    fs::unlink(&path::join(&[&runtime.embedding_model_dir, "Fixture", "mini-model", "config.json"])).await.unwrap();
    assert!(!ready(None, None).await, "a model file is gone");
}

/// `h` with the pinned version installed holding the model answered (an install from before the model changed).
async fn installed_with_old_model(h: &Harness) -> FakeModel {
    let old = make_model(FakeModelOptions { id: Some("Xenova/all-MiniLM-L6-v2"), tag: Some("-minilm") });
    for (path, bytes) in &old.files {
        h.serve(&old.spec.file_url(path), bytes);
    }
    let options = h.options(&old.spec, daemon_env(), AbortSignal::never());
    install_knowledge_runtime(&h.runtime_dir, &pinned(), &h.host.deps(), options).await.unwrap();
    old
}

/// readiness splits myKG from the model: another model's install runs but lacks this model
#[rt::test]
async fn readiness_splits_mykg_from_the_model() {
    let h = harness().await;
    installed_with_old_model(&h).await;
    let mut options =
        KnowledgeReadyOptions { overlay_digest_now: overlay_digest("0.4", None).await.ok(), encodings: Some(h.encodings()), model: None };
    assert!(knowledge_mykg_ready(&h.runtime_dir, MYKG_PINNED_VERSION, &options).await);
    assert!(!knowledge_model_ready(&h.runtime_dir, MYKG_PINNED_VERSION, Some(&h.model.spec)).await);
    options = KnowledgeReadyOptions { model: Some(h.model.spec.clone()), ..Default::default() };
    assert!(!knowledge_runtime_ready(&h.runtime_dir, MYKG_PINNED_VERSION, &options).await);
    // The pinned model: e5's prefixes, 512 tokens, thresholds ordered minimum < good < strong < duplicate.
    let model = &*EMBEDDING_MODEL;
    assert_eq!(model.id, "Xenova/multilingual-e5-small");
    assert_eq!((model.query_prefix.as_str(), model.passage_prefix.as_str(), model.max_tokens), ("query: ", "passage: ", 512));
    let t = model.thresholds;
    assert!([0.0, t.minimum, t.good, t.strong, t.duplicate, 1.0].is_sorted_by(|a, b| a < b));
    assert!(model.files.iter().any(|file| file.path == "onnx/model_quantized.onnx"));
    let url = format!("https://huggingface.co/Xenova/multilingual-e5-small/resolve/{}/config.json", model.revision);
    assert_eq!(model.file_url("config.json"), url);
}

/// an install with another model is repaired with the model alone, the rest of the version untouched
#[rt::test]
async fn another_model_is_repaired_alone() {
    let h = harness().await;
    installed_with_old_model(&h).await;
    let version_dir = h.version_dir();
    // A field a newer Orquester may have written survives the rewrite.
    let manifest_path = path::join(&[&version_dir, "runtime.json"]);
    let written = json::parse(&read_text(&[&manifest_path])).unwrap();
    let mut newer = written.clone();
    newer["futureField"] = json!({ "kept": true });
    fs::write_file(&manifest_path, json::stringify(&newer)).await.unwrap();
    let mykg = path::join(&[&version_dir, "venv", "bin", "mykg"]);
    let venv_before = fs::stat(&mykg).await.unwrap();
    let shipped = KnowledgeReadyOptions {
        overlay_digest_now: overlay_digest("0.4", None).await.ok(),
        model: Some(h.model.spec.clone()),
        encodings: Some(h.encodings()),
    };
    let repairable =
        async |release: MykgRelease, options: &KnowledgeReadyOptions| knowledge_model_repairable(&h.runtime_dir, &release, options).await;
    assert!(repairable(pinned(), &shipped).await);
    assert!(!repairable(release(MYKG_PINNED_VERSION, &newer_sha()), &shipped).await, "another wheel: a full install");
    assert!(!repairable(release("0.4.11", &newer_sha()), &shipped).await, "not installed");
    let other_overlay = KnowledgeReadyOptions { overlay_digest_now: Some("f".repeat(64)), ..shipped.clone() };
    assert!(!repairable(pinned(), &other_overlay).await, "another overlay: a full install");

    let before = h.host.calls.borrow().clone();
    let installed = h.install_model(AbortSignal::never()).await.unwrap();
    assert_eq!((installed.version.as_str(), installed.installed_at.as_str()), (MYKG_PINNED_VERSION, PINNED_AT));
    assert_eq!(installed.integrity, format!("sha256:{MYKG_PINNED_WHEEL_SHA256}"));
    // Only the model's files were fetched; no uv, no smoke test.
    let calls = h.host.calls.borrow().clone();
    assert_eq!(calls.run.len(), before.run.len());
    let fetched: Vec<_> = h.model.spec.files.iter().map(|file| h.model.spec.file_url(&file.path)).collect();
    assert_eq!(calls.downloads[before.downloads.len()..], fetched);
    assert!(knowledge_runtime_ready(&h.runtime_dir, MYKG_PINNED_VERSION, &shipped).await);
    assert!(!repairable(pinned(), &shipped).await, "nothing left to repair");
    // The old model is gone, the new one sits where the embedder looks.
    assert_eq!(listing(&path::join(&[&version_dir, "models"])), ["Fixture"]);
    for (path, bytes) in &h.model.files {
        assert_eq!(read(&[&version_dir, "models", "Fixture", "mini-model", path]), *bytes);
    }
    let manifest = json::parse(&read_text(&[&manifest_path])).unwrap();
    let model = json!({
        "id": h.model.spec.id,
        "revision": h.model.spec.revision,
        "dimensions": 384,
        "queryPrefix": "query: ",
        "passagePrefix": "passage: ",
        "maxTokens": 512,
    });
    assert_eq!(manifest["embeddingModel"], model);
    assert_eq!(manifest["futureField"], json!({ "kept": true }));
    assert_eq!(manifest["installedAt"], written["installedAt"], "myKG's install time stays");
    assert_eq!(manifest["overlay"]["digest"].as_str(), shipped.overlay_digest_now.as_deref());
    assert_eq!(fs::stat(&mykg).await.unwrap().mtime_ms(), venv_before.mtime_ms());
    assert_eq!(h.staged(), NOTHING);
}

/// a model download that does not match its hash is refused and leaves the version as it was
#[rt::test]
async fn a_bad_model_download_is_refused() {
    let h = harness().await;
    let old = installed_with_old_model(&h).await;
    let version_dir = h.version_dir();
    let before = read(&[&version_dir, "runtime.json"]);

    h.serve(&h.model.spec.file_url("onnx/model_quantized.onnx"), "tampered bytes");
    let tampered = "Fixture/mini-model/onnx/model_quantized.onnx does not match its sha256";
    fails_at(h.install_model(AbortSignal::never()).await, KnowledgeInstallStep::Model, tampered);
    h.host.downloads.borrow_mut().shift_remove(&h.model.spec.file_url("config.json"));
    fails_at(h.install_model(AbortSignal::never()).await, KnowledgeInstallStep::Model, "HTTP 404");
    let abort = AbortController::new();
    abort.abort();
    fails_at(h.install_model(abort.signal()).await, KnowledgeInstallStep::Model, "cancelled");

    assert_eq!(read(&[&version_dir, "runtime.json"]), before);
    for (path, bytes) in &old.files {
        assert_eq!(read(&[&version_dir, "models", "Xenova", "all-MiniLM-L6-v2", path]), *bytes);
    }
    assert!(knowledge_mykg_ready(&h.runtime_dir, MYKG_PINNED_VERSION, &KnowledgeReadyOptions::default()).await);
    assert_eq!(h.staged(), NOTHING);

    // A version no longer installed from the same wheel is not touched.
    fs::rm(&version_dir, RmOptions::RECURSIVE).await.unwrap();
    for (path, bytes) in &h.model.files {
        h.serve(&h.model.spec.file_url(path), bytes);
    }
    fails_at(h.install_model(AbortSignal::never()).await, KnowledgeInstallStep::Install, "not installed from the same wheel");
    assert_eq!(h.versions(), NOTHING);
}

/// prune keeps only the named versions
#[rt::test]
async fn prune_keeps_the_named_versions() {
    let h = harness().await;
    for version in ["0.4.10", "0.4.11", "0.4.12"] {
        fs::mkdir(&knowledge_version_dir(&h.runtime_dir, version), MkdirOptions::RECURSIVE).await.unwrap();
    }
    prune_knowledge_versions(&h.runtime_dir, &["0.4.12".to_owned(), "0.4.11".to_owned()]).await.unwrap();
    assert_eq!(h.versions(), ["0.4.11", "0.4.12"]);
    prune_knowledge_versions(&h.root.join("nowhere"), &[]).await.unwrap();
}

/// latest is the newest usable patch of the pinned minor line; the pin resolves offline
#[rt::test]
async fn latest_is_the_newest_usable_patch() {
    let h = harness().await;
    let fetch_json = h.host.deps().fetch_json;
    let resolve = async |pinned: Option<&str>| resolve_mykg_release(&fetch_json, AbortSignal::never(), pinned).await;
    assert_eq!(resolve(None).await.unwrap(), pinned());

    let sdist = json!({ "filename": "mykg-0.4.13.tar.gz", "packagetype": "sdist", "digests": { "sha256": "d".repeat(64) } });
    for (version, file) in [
        ("0.4.9", pypi_wheel("0.4.9", &"9".repeat(64), false)),
        ("0.4.11", pypi_wheel("0.4.11", &"b".repeat(64), false)),
        ("0.4.12", pypi_wheel("0.4.12", &"c".repeat(64), true)),
        ("0.4.13", sdist),
        ("0.4.14rc1", pypi_wheel("0.4.14rc1", &"e".repeat(64), false)),
        ("0.5.0", pypi_wheel("0.5.0", &"f".repeat(64), false)),
    ] {
        h.host.pypi.borrow_mut().insert(version.to_owned(), vec![file]);
    }
    let newest = release("0.4.11", &"b".repeat(64));
    assert_eq!(resolve(None).await.unwrap(), newest);

    h.host.calls.borrow_mut().json.clear();
    assert_eq!(resolve(Some(MYKG_PINNED_VERSION)).await.unwrap(), pinned());
    assert_eq!(h.host.calls.borrow().json, NOTHING, "the pinned version needs no lookup");
    assert_eq!(resolve(Some("0.4.11")).await.unwrap(), newest);
    fails_at(resolve(Some("0.4.12")).await, KnowledgeInstallStep::Registry, "no usable wheel");
    fails_at(resolve(Some("0.5.0")).await, KnowledgeInstallStep::Registry, "not a 0.4.x release");

    h.host.pypi_down.set(true);
    fails_at(resolve(None).await, KnowledgeInstallStep::Registry, "");
}

/// the uv pins: one build per supported host, none elsewhere
#[test]
fn the_uv_pins() {
    for (platform, arch, libc, target) in [
        ("linux", "x64", HostLibc::Glibc, Some("x86_64-unknown-linux-gnu")),
        ("linux", "x64", HostLibc::Musl, Some("x86_64-unknown-linux-musl")),
        ("linux", "arm64", HostLibc::Glibc, Some("aarch64-unknown-linux-gnu")),
        ("linux", "arm64", HostLibc::Musl, Some("aarch64-unknown-linux-musl")),
        // The pinned lock has no Intel-macOS wheel of cryptography 49 (and nothing is built from source).
        ("darwin", "x64", HostLibc::Glibc, None),
        ("darwin", "arm64", HostLibc::Glibc, Some("aarch64-apple-darwin")),
        ("win32", "x64", HostLibc::Glibc, None),
        ("linux", "riscv64", HostLibc::Glibc, None),
        ("freebsd", "x64", HostLibc::Glibc, None),
    ] {
        assert_eq!(uv_build_for(platform, arch, libc).map(|build| build.target).as_deref(), target, "{platform}-{arch}-{libc}");
    }
    let build = uv_build_for("linux", "x64", HostLibc::Glibc).unwrap();
    assert_eq!(build.url, "https://github.com/astral-sh/uv/releases/download/0.13.4/uv-x86_64-unknown-linux-gnu.tar.gz");
    assert_eq!(build.sha256_url, format!("{}.sha256", build.url));
    for (host, pin) in UV_BUILDS {
        assert!(sha256_pattern().test(pin.sha256), "{host}");
    }
}

/// the shipped lock pins the pinned myKG by its wheel hash and every dependency by version
#[test]
fn the_shipped_lock() {
    let lock = re!(r"^#.*$", "gm").replace(&shipped_lock(), "");
    let requirements = re!(r"\n(?=\S)").split(str16::trim(&lock));
    let mykg = requirements.iter().find(|block| block.starts_with(&format!("mykg=={MYKG_PINNED_VERSION} "))).unwrap();
    assert!(mykg.contains(&format!("--hash=sha256:{MYKG_PINNED_WHEEL_SHA256}")), "the pinned wheel is hashed in its requirement");
    for block in requirements {
        let line = block.split('\n').next().unwrap();
        assert!(re!(r"^[A-Za-z0-9._-]+==[^\s;]+(?:\s*;.*)?\s*\\?$").test(line), "every requirement is pinned: {line}");
        assert!(re!(r"--hash=sha256:[0-9a-f]{64}\b").test(block), "every requirement has an integrity hash: {line}");
    }
}
