//! Port of apps/daemon/src/knowledge/install/live.test.ts
//!
//! The real install, over the network, into a temp dir: uv from GitHub, CPython 3.12, myKG from PyPI with the shipped lock, the overlay, tiktoken's
//! encodings, the config smoke test, the model from Hugging Face. Runs only with `--ignored` and
//! ORQUESTER_KG_LIVE_INSTALL=1 (a few minutes and a few hundred MB). Keep the dir for a look with ORQUESTER_KG_LIVE_KEEP=1.
use super::*;
use crate::knowledge::install::pins::uv_build_for;
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::{HostLibc, detect_host_libc};
use rt::testing::temp_dir;
use serde_json::json;

/// live: the pinned runtime installs, relocates and runs
#[rt::test]
#[ignore = "needs ORQUESTER_KG_LIVE_INSTALL"]
async fn the_pinned_runtime_installs_and_runs() {
    assert_eq!(rt::env::get("ORQUESTER_KG_LIVE_INSTALL").as_deref(), Some("1"), "ORQUESTER_KG_LIVE_INSTALL=1 is set");
    let (platform, arch) = (rt::process::platform(), rt::process::arch());
    let uv = uv_build_for(platform, arch, if platform == "linux" { detect_host_libc() } else { HostLibc::Glibc });
    let uv = uv.unwrap_or_else(|| panic!("uv has no build for {platform}/{arch}"));
    let temp = temp_dir("orq-kg-live-");
    let root = temp.path().to_owned();
    // Removed at the end, a failed one too, unless it is to be kept.
    let _temp = if rt::env::get("ORQUESTER_KG_LIVE_KEEP").as_deref() == Some("1") {
        std::mem::forget(temp);
        None
    } else {
        Some(temp)
    };
    let in_root = |name: &str| path::join(&[&root, name]);
    let runtime_dir = in_root("runtime");
    // Where uv would write under the daemon user's HOME without the runtime's own env.
    let home = rt::env::get("HOME").unwrap_or_else(|| "/nonexistent".to_owned());
    let home_dirs = [".", ".local/bin", ".local/share/uv/python", ".config/uv"].map(|dir| path::join(&[&home, dir]));
    let snapshot = || home_dirs.each_ref().map(|dir| fs::sync::readdir(dir).unwrap_or_default());
    let home_before = snapshot();

    let signal = AbortSignal::never();
    let deps = default_knowledge_installer_deps();
    let release = resolve_mykg_release(&deps.fetch_json, signal.clone(), Some(MYKG_PINNED_VERSION)).await.unwrap();
    let started = rt::time::now_ms();
    let path_env = || rt::env::get("PATH").map(|value| ("PATH".to_owned(), value));
    let proxy = rt::env::truthy("HTTPS_PROXY").map(|value| ("HTTPS_PROXY".to_owned(), value));
    let options = InstallKnowledgeRuntimeOptions { uv, env: path_env().into_iter().chain(proxy).collect(), signal: signal.clone(), ..Default::default() };
    let installed = install_knowledge_runtime(&runtime_dir, &release, &deps, options).await.unwrap();
    let seconds = num::round((rt::time::now_ms() - started) as f64 / 1000.0);
    assert_eq!(installed.version, MYKG_PINNED_VERSION);
    let ready = KnowledgeReadyOptions { overlay_digest_now: overlay_digest(MYKG_LINE, None).await.ok(), ..Default::default() };
    assert!(knowledge_runtime_ready(&runtime_dir, MYKG_PINNED_VERSION, &ready).await);

    // From its final place (the venv was built in staging and renamed): it still runs.
    let runtime = knowledge_runtime_of(&runtime_dir, MYKG_PINNED_VERSION, None, true);
    let version_dir = knowledge_version_dir(&runtime_dir, MYKG_PINNED_VERSION);
    let venv = path::join(&[&version_dir, "venv"]);
    let mut env = mykg_env(&runtime_dir, &venv, &path_env().into_iter().collect());
    let run = async |command: &str, args: &[&str], cwd: &str, env: &Env| {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let options = CommandOptions { cwd: cwd.to_owned(), env: env.clone(), timeout_ms: 60_000, signal: signal.clone() };
        let result = run_command(command, &args, options).await.unwrap();
        assert_eq!(result.exit_code, Some(0), "{}", result.stderr);
        result.stdout
    };
    assert!(run(&runtime.mykg_bin, &["--help"], &root, &env).await.contains("extract-graph"));
    let script = "import mykg.prompts as p, sys; print(sys.version.split()[0]); print(p.load_prompt('pass2/system').splitlines()[0])";
    assert!(run(&runtime.python_bin, &["-I", "-c", script], &root, &env).await.starts_with("3.12."));
    let libs = fs::readdir(&path::join(&[&venv, "lib"])).await.unwrap();
    let lib = libs.iter().find(|name| name.starts_with("python3.")).unwrap();
    let prompts = path::join(&[&venv, "lib", lib, "site-packages", "mykg", "prompts"]);
    assert!(overlay_applied(MYKG_LINE, &prompts, None).await.unwrap());

    // tiktoken's encodings, and the config check again from the final place: the generated config loads and the encoding comes from the runtime's
    // cache with tiktoken's downloader disabled.
    for encoding in TIKTOKEN_ENCODINGS {
        let cached = path::join(&[&runtime.tiktoken_cache_dir, &tiktoken_cache_key(&encoding.url)]);
        assert_eq!(sha256_hex(&cached).await.unwrap(), encoding.sha256, "{}", encoding.name);
    }
    let mykg_dir = in_root("mykg");
    fs::mkdir(&mykg_dir, MkdirOptions::new()).await.unwrap();
    write_mykg_config(&mykg_dir, &MykgConfigOptions { concurrency: 4, model: None }).await.unwrap();
    env.insert("TIKTOKEN_CACHE_DIR".to_owned(), runtime.tiktoken_cache_dir.clone());
    let intermediate = path::join(&[&mykg_dir, "intermediate"]);
    let check = run(&runtime.python_bin, &["-I", "-c", MYKG_CONFIG_CHECK, MYKG_PROFILE, &intermediate], &mykg_dir, &env).await;
    let mut report = json::parse(str16::trim(&check).split('\n').next_back().unwrap()).unwrap();
    report.as_object_mut().unwrap().shift_remove("config");
    assert_eq!(report, json!({ "profile": MYKG_PROFILE, "provider": "agent", "adapter": "AgentAdapter", "encoding": "cl100k_base" }));
    println!("config check: {}", str16::trim(&check));

    for file in &EMBEDDING_MODEL.files {
        let model_file = path::join(&[&runtime.embedding_model_dir, &EMBEDDING_MODEL.id, &file.path]);
        assert_eq!(sha256_hex(&model_file).await.unwrap(), file.sha256, "{}", file.path);
    }
    assert!(fs::stat(&knowledge_home_dir(&runtime_dir)).await.unwrap().is_directory());
    for ((dir, before), after) in home_dirs.iter().zip(&home_before).zip(&snapshot()) {
        let added: Vec<_> = after.iter().filter(|name| !before.contains(name) && re!("python|uv|mykg", "i").test(name)).collect();
        assert!(added.is_empty(), "the install wrote {added:?} into {dir}");
    }

    let mut sizes = vec![];
    for dir in [&runtime_dir, &path::join(&[&runtime_dir, "versions"]), &path::join(&[&runtime_dir, "python"]), &runtime.embedding_model_dir] {
        sizes.push(exec_file("du", &["-sh", dir], ExecFileOptions::default()).await.unwrap().stdout);
    }
    let manifest = read_knowledge_manifest(&version_dir).await.unwrap();
    println!("installed myKG {} with uv {} in {seconds}s; sizes:\n{}", installed.version, manifest["uvVersion"].as_str().unwrap(), sizes.concat());
}
