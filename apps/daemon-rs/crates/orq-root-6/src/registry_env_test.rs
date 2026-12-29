//! Port of apps/daemon/src/registry-env.test.ts
use super::*;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

/// This test resolves only what it is given: `RegistryService` resolves every catalog entry against PATH and HOME, and `init()` runs each
/// agent it finds with `--version` in the background. So HOME is a scratch dir and PATH an empty one (the environment is this thread's own);
/// the one entry the test writes names its bin by absolute path.
fn sandbox() -> TempDir {
    let sandbox = temp_dir("orquester-registry-sandbox-");
    std::fs::create_dir(sandbox.join("bin")).unwrap();
    rt::env::set("HOME", &*sandbox);
    rt::env::set("PATH", &sandbox.join("bin"));
    sandbox
}

/// "parseEnvFile handles common dotenv syntax"
#[test]
fn parse_env_file_handles_common_dotenv_syntax() {
    let parsed = parse_env_file(
        r#"
# comment
HTTPS_PROXY=http://proxy.example:8080
HTTP_PROXY='http://proxy.example:8080'
export NO_PROXY="localhost,127.0.0.1,::1"
bad-key=ignored
NO_VALUE
ESCAPED="C:\\new\\\"x\"\n\d"
"#,
    );
    assert_eq!(
        rt::json::to_value(&parsed),
        json!({
            "HTTPS_PROXY": "http://proxy.example:8080",
            "HTTP_PROXY": "http://proxy.example:8080",
            "NO_PROXY": "localhost,127.0.0.1,::1",
            "ESCAPED": "C:\\new\\\"x\"\n\\d",
        })
    );
}

/// "RegistryService applies per-launcher env files without exposing them in registry responses"
#[rt::test]
async fn applies_per_launcher_env_files_without_exposing_them() {
    let sandbox = sandbox();
    let root = temp_dir("orquester-registry-env-");
    root.write("agents.json", json!([{ "id": "opencode", "name": "OpenCode", "kind": "agent", "bin": ["/usr/bin/true"] }]).to_string());
    root.write(
        "env/opencode.env",
        "HTTPS_PROXY=http://proxy.example:8080\nHTTP_PROXY=http://proxy.example:8080\nNO_PROXY=localhost,127.0.0.1,::1",
    );

    let registry = RegistryService::new(&*root);
    registry.init().await;

    let env = registry.get("opencode").unwrap().env.unwrap();
    assert_eq!(env["HTTPS_PROXY"], "http://proxy.example:8080");
    assert_eq!(env["NO_PROXY"], "localhost,127.0.0.1,::1");

    let listed = registry.list().agents.into_iter().find(|entry| entry.id == "opencode").unwrap();
    assert!(listed.enabled);
    assert_eq!(listed.env, None);
    let home_bin = sandbox.join(".local/bin/agy");
    assert!(registry.get("agy").unwrap().bin.contains(&home_bin), "$HOME is the one init() runs with");
}

/// "opening a target whose binary has gone reports that it did not start"
#[rt::test]
async fn opening_a_target_whose_binary_has_gone_reports_it() {
    let _sandbox = sandbox();
    let root = temp_dir("orquester-registry-open-");
    let bin = root.join("editor");
    std::os::unix::fs::symlink("/bin/sh", &bin).unwrap();
    root.write("ides.json", json!([{ "id": "editor", "name": "Editor", "bin": bin }]).to_string());
    let registry = RegistryService::new(&*root);
    registry.init().await;
    assert_eq!(registry.open_target("editor", &root), OpenResult { ok: true, message: None });

    std::fs::remove_file(&bin).unwrap();
    let gone = OpenResult { ok: false, message: Some(format!("Could not start {bin}.")) };
    assert_eq!(registry.open_target("editor", &root), gone);
}

/// A registry whose OpenCode answers `--version` with this script.
async fn registry_asking(sandbox: &TempDir, script: &str) -> Rc<RegistryService> {
    let bin = sandbox.join("bin/opencode");
    std::fs::write(&bin, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    sandbox.write("agents.json", json!([{ "id": "opencode", "name": "OpenCode", "bin": bin, "versionFlag": "--version" }]).to_string());
    let registry = RegistryService::new(&**sandbox);
    registry.init().await;
    registry
}

/// Not in TS: who waits for the detection the boot started reads the version it found, and does not wait for an entry without one.
#[rt::test]
async fn answers_when_the_version_detection_is_over() {
    let sandbox = sandbox();
    let registry = registry_asking(&sandbox, "echo 1.2.3").await;
    registry.version_detected("opencode").await;
    assert_eq!(registry.get("opencode").unwrap().version.as_deref(), Some("1.2.3"));
    assert!(registry.version_detected("claude").is_settled());
}

/// Not in TS: a CLI that hangs on `--version` does not hold them back.
#[rt::test(paused)]
async fn stops_waiting_for_a_version_that_does_not_come() {
    let sandbox = sandbox();
    let registry = registry_asking(&sandbox, "exec /bin/sleep 2").await;
    registry.version_detected("opencode").await;
    assert_eq!(registry.get("opencode").unwrap().version, None);
}

/// "the Claude entry turns its task tools on, and a per-launcher env file still decides"
#[rt::test]
async fn claude_entry_turns_its_task_tools_on_and_the_env_file_decides() {
    let _sandbox = sandbox();
    let root = temp_dir("orquester-registry-todo-");
    let registry = RegistryService::new(&*root);
    registry.init().await;
    assert_eq!(registry.get("claude").unwrap().env.unwrap()["CLAUDE_CODE_ENABLE_TODO_TOOLS"], "1");

    root.write("env/claude.env", "CLAUDE_CODE_ENABLE_TODO_TOOLS=0\n");
    let overridden = RegistryService::new(&*root);
    overridden.init().await;
    let env = overridden.get("claude").unwrap().env.unwrap();
    assert_eq!(env["CLAUDE_CODE_ENABLE_TODO_TOOLS"], "0");
    assert_eq!(env["CLAUDE_CODE_NO_FLICKER"], "1");
}
