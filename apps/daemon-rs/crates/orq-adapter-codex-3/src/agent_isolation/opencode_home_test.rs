//! Port of apps/daemon/src/agent-isolation/opencode-home.test.ts
use super::*;
use rt::testing::{fixture_path, temp_dir};

/// names the config files and non-empty item dirs of ~/.opencode that OpenCode would load
#[rt::test]
async fn names_the_config_files_and_non_empty_item_dirs() {
    let root = temp_dir("orq-opencode-home-");
    root.write("home/.opencode/opencode.json", "{}");
    root.write("home/.opencode/command/x.md", "x");
    root.write("home/.opencode/agents/a.md", "a");
    root.write("home/.opencode/plugin/p.js", "p");
    let dot = root.join("home/.opencode");
    fs::mkdir(&join(&[&dot, "skills"]), MkdirOptions::RECURSIVE).await.unwrap(); // empty: loads nothing
    root.write("shared-tools/t.ts", "t");
    fs::symlink(&root.join("shared-tools"), &join(&[&dot, "tools"])).await.unwrap(); // a symlinked item dir counts
    fs::symlink(&root.join("gone.jsonc"), &join(&[&dot, "opencode.jsonc"])).await.unwrap(); // dangling: nothing to load
    // What OpenCode or its installer writes there by itself is not config.
    root.write("home/.opencode/bin/opencode", "bin");
    root.write("home/.opencode/package.json", "{}");
    root.write("home/.opencode/node_modules/x/index.js", "x");
    root.write("home/.opencode/.gitignore", "x");
    root.write("home/.opencode/bun.lock", "x");
    assert_eq!(opencode_home_config_items(&root.join("home")).await, ["agents/", "command/", "opencode.json", "plugin/", "tools/"]);
}

/// answers nothing for a home without ~/.opencode, or with only non-config entries
#[rt::test]
async fn answers_nothing_for_a_home_without_config() {
    let root = temp_dir("orq-opencode-home-");
    assert_eq!(opencode_home_config_items(&root.join("none")).await, Vec::<String>::new());
    root.write("bin-only/.opencode/bin/opencode", "bin");
    assert_eq!(opencode_home_config_items(&root.join("bin-only")).await, Vec::<String>::new());
}

async fn probe(flags: &[&str], timeout_ms: i64) -> OpencodeTestHomeProbe {
    let root = temp_dir("orq-opencode-home-");
    let fake = fixture_path("agent-isolation/testing/fake-opencode-debug-config.mjs");
    let result = probe_opencode_test_home(ProbeOpencodeTestHomeOptions {
        opencode_bin: rt::process::node_path(),
        scratch_dir: root.join("scratch"),
        args: [fake.as_str()].iter().chain(flags).map(|arg| arg.to_string()).collect(),
        path: None,
        timeout_ms: Some(timeout_ms),
    })
    .await;
    assert_eq!(fs::readdir(&root).await.unwrap(), Vec::<String>::new(), "the scratch dir is removed");
    result
}

fn assert_reason(result: &OpencodeTestHomeProbe, needle: &str) {
    let reason = result.reason().expect("not effective");
    assert!(reason.contains(needle), "{reason:?} should contain {needle:?}");
}

/// is effective when the canary loads without the override and not with it
#[rt::test]
async fn is_effective_when_the_canary_loads_only_without_the_override() {
    assert_eq!(probe(&[], 60_000).await, OpencodeTestHomeProbe::Effective);
}

/// is not effective for an OpenCode that ignores the variable
#[rt::test]
async fn is_not_effective_for_an_opencode_that_ignores_the_variable() {
    assert_reason(&probe(&["--ignore-test-home"], 60_000).await, "still loads ~/.opencode");
}

/// is inconclusive (not effective) when the control run does not load ~/.opencode
#[rt::test]
async fn is_inconclusive_when_the_control_run_does_not_load_it() {
    assert_reason(&probe(&["--no-home-config"], 60_000).await, "control");
}

/// is not effective when OpenCode fails, prints no JSON or hangs
#[rt::test]
async fn is_not_effective_when_opencode_fails_prints_no_json_or_hangs() {
    assert_reason(&probe(&["--exit=3"], 60_000).await, "exited with code 3: boom");
    assert_reason(&probe(&["--garbage"], 60_000).await, "did not print JSON");
    assert_reason(&probe(&["--hang"], 300).await, "timed out");
}

/// is not effective for a binary that cannot start
#[rt::test]
async fn is_not_effective_for_a_binary_that_cannot_start() {
    let root = temp_dir("orq-opencode-home-");
    let options = ProbeOpencodeTestHomeOptions {
        opencode_bin: "/nonexistent/opencode".into(),
        scratch_dir: root.join("scratch"),
        ..Default::default()
    };
    assert!(!probe_opencode_test_home(options).await.effective());
}
