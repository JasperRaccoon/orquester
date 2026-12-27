//! Port of apps/daemon/src/agent-host/boxes/launch-info.test.ts (`launch_info.rs` itself is in `orq-agent-host-orchestration-1`).
use super::box_env::{BuildBoxProviderEnvInput, build_box_provider_env};
use orq_agent_host_orchestration_1::agent_host::boxes::launch_info::{join_box_path, map_host_value, parse_host_thread_box};
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::{
    LaunchConfigRequest, LaunchConfigStore, create_file_launch_config_store, launch_config_from_request,
};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_api_5::api_pkg::{BoxOs, BoxPathMap};
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use orq_boxes_1::boxes::contracts::SessionToolingContribution;
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, local_sys_info};
use rt::testing::temp_dir;
use rt::{Env, json as rt_json};
use serde_json::{Value, json};

fn windows() -> BoxPathMap {
    BoxPathMap::WindowsPrefix { prefix: "C:\\orq".into() }
}

fn sys(os: BoxOs, home: &str, agent_path: &str) -> Value {
    let overrides = BoxSysInfoOverrides { os: Some(os), home: Some(home.into()), agent_path: Some(agent_path.into()), ..Default::default() };
    rt_json::to_value(&local_sys_info(overrides))
}

/// The box launch field, its keys replaced by those of `overrides`.
fn launch_box(overrides: Value) -> Value {
    let mut field = json!({
        "boxId": "box-1",
        "socketPath": "/appdir/daemon/boxes/sockets/box-1.sock",
        "sys": sys(BoxOs::Linux, "/root", "/usr/local/bin/orq-agent"),
        "paths": { "kind": "identity" },
        "tooling": { "pathPrepend": ["/var/lib/orq-agent/tools/bin"], "env": { "TSRS": "1" }, "nodeRequire": ["/var/lib/orq-agent/preload.cjs"] }
    });
    rt_json::spread(field.as_object_mut().unwrap(), &overrides);
    field
}

fn parsed(overrides: Value) -> Option<HostThreadBox> {
    parse_host_thread_box(&launch_box(overrides))
}

fn env(entries: &[(&str, &str)]) -> Env {
    entries.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}

/// "a box launch field reads field-wise; one without its facts is refused"
#[rt::test]
async fn a_box_launch_field_reads_field_wise() {
    let read = parsed(json!({})).unwrap();
    assert_eq!(read.box_id, "box-1");
    assert_eq!(read.paths, BoxPathMap::Identity);
    assert_eq!(read.tooling.path_prepend, ["/var/lib/orq-agent/tools/bin"]);
    assert_eq!(parsed(json!({ "boxId": "../x" })), None);
    assert_eq!(parsed(json!({ "sys": { "os": "linux" } })), None);
    assert_eq!(parsed(json!({ "paths": { "kind": "future" } })), None);
    // Only a launch field that says so allows system packages (one from an older daemon does not).
    assert_eq!(parsed(json!({ "systemPackages": true })).unwrap().system_packages, Some(true));
    assert_eq!(read.system_packages, None);
    // A tooling block that does not read is no tooling, never a refusal.
    assert_eq!(parsed(json!({ "tooling": "nope" })).unwrap().tooling, SessionToolingContribution::default());
}

/// "host paths map unchanged into a POSIX box and under C:\orq into a Windows one"
#[rt::test]
async fn host_paths_map_into_the_box() {
    assert_eq!(map_host_value(&BoxPathMap::Identity, "/var/lib/orquester/x"), "/var/lib/orquester/x");
    assert_eq!(map_host_value(&windows(), "/var/lib/orquester/workspaces/w/p"), "C:\\orq\\var\\lib\\orquester\\workspaces\\w\\p");
    // A PATH-like list maps entry by entry, with the box's delimiter.
    assert_eq!(map_host_value(&windows(), "/a/bin:/b/bin"), "C:\\orq\\a\\bin;C:\\orq\\b\\bin");
    // Anything that is not an absolute path is not a path.
    assert_eq!(map_host_value(&windows(), "1"), "1");
    assert_eq!(map_host_value(&windows(), "https://example.com/x"), "https://example.com/x");
    assert_eq!(join_box_path(BoxOs::Win32, "C:\\Users\\box\\", &[".local", "bin"]), "C:\\Users\\box\\.local\\bin");
    assert_eq!(join_box_path(BoxOs::Linux, "/home/box", &[".local/", "bin"]), "/home/box/.local/bin");
}

/// "launch.json keeps the box; one that no longer reads marks the config so the start fails"
#[rt::test]
async fn launch_json_keeps_the_box() {
    let root = temp_dir("box-launch-config-");
    let store = create_file_launch_config_store(root.path());
    let request = LaunchConfigRequest { launch_env: Some(env(&[("A", "1")])), box_: Some(launch_box(json!({}))), ..Default::default() };
    let config = launch_config_from_request(request, None);
    assert_eq!(config.box_.as_ref().unwrap().box_id, "box-1");
    store.save("t1", &config).await.unwrap();
    let loaded = store.load("t1").await.unwrap().unwrap();
    assert_eq!(loaded.box_.unwrap().socket_path, "/appdir/daemon/boxes/sockets/box-1.sock");
    assert!(!loaded.box_unreadable);
    // A field that is there but does not read is never "no box" (the CLI would run here instead).
    let request = LaunchConfigRequest { box_: Some(json!({ "boxId": "box-1" })), ..Default::default() };
    let broken = launch_config_from_request(request, None);
    assert_eq!(broken.box_, None);
    assert!(broken.box_unreadable);
    store.save("t2", &broken).await.unwrap();
    assert!(store.load("t2").await.unwrap().unwrap().box_unreadable);
    let file = rt::fs::read_file_to_string(&root.join("threads/t1/launch.json")).await.unwrap();
    assert_eq!(rt_json::parse(&file).unwrap()["box"]["boxId"], "box-1");
}

/// "the box env drops the host's own variables and credentials and applies the box's tooling"
#[rt::test]
async fn the_box_env_drops_the_hosts_own_variables() {
    let host_env = env(&[
        ("PATH", "/host/bin"),
        ("HOME", "/var/lib/orquester"),
        ("TMPDIR", "/var/lib/orquester/tmp"),
        ("NODE_OPTIONS", "--require \"/var/lib/orquester/plugins/ts-rust/preload.cjs\""),
        ("CLAUDE_CONFIG_DIR", "/var/lib/orquester/daemon/agent-accounts/claude/a1/home"),
        ("ANTHROPIC_API_KEY", "sk-ant-host-secret"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "host-token"),
        ("ORQUESTER_SESSION_ID", "thread-1"),
        ("ORQUESTER_AGENT_LAUNCH", "launch-1"),
        ("CLAUDE_CODE_NO_FLICKER", "1"),
    ]);
    let built = build_box_provider_env(BuildBoxProviderEnvInput {
        host_env: &host_env,
        adapter: AgentAdapterId::Claude,
        box_: &parsed(json!({})).unwrap(),
        box_path: "/usr/local/bin:/usr/bin:/bin",
    });
    let var = |name: &str| built.env.get(name).map(String::as_str);
    assert_eq!(var("PATH"), Some("/var/lib/orq-agent/tools/bin:/usr/local/bin:/usr/bin:/bin"));
    assert_eq!(var("HOME"), Some("/root"));
    assert_eq!(var("TMPDIR"), None);
    assert_eq!(var("NODE_OPTIONS"), Some("--require \"/var/lib/orq-agent/preload.cjs\""));
    assert_eq!(var("ANTHROPIC_API_KEY"), None);
    assert_eq!(var("CLAUDE_CODE_OAUTH_TOKEN"), None);
    assert_eq!(var("CLAUDE_CONFIG_DIR"), Some("/var/lib/orquester/daemon/agent-accounts/claude/a1/home"));
    assert_eq!(var("ORQUESTER_SESSION_ID"), Some("thread-1"));
    assert_eq!(var("ORQUESTER_AGENT_LAUNCH"), Some("launch-1"));
    assert_eq!(var("CLAUDE_CODE_NO_FLICKER"), Some("1"));
    assert_eq!(var("TSRS"), Some("1"));
    assert_eq!(var("DISABLE_AUTOUPDATER"), Some("1"), "plugins update on the host and sync down");
    // What the box's own agent environment may hold is removed too.
    let unsets = |name: &str| built.unset.iter().any(|unset| unset == name);
    assert!(unsets("ANTHROPIC_API_KEY"));
    assert!(unsets("CLAUDE_CODE_OAUTH_TOKEN"));
    assert!(!unsets("NODE_OPTIONS"));
}

/// "a Windows box gets its Path in its own syntax, its homes mapped, and no host NODE_OPTIONS"
#[rt::test]
async fn a_windows_box_gets_its_path_in_its_own_syntax() {
    let box_ = parsed(json!({
        "sys": sys(BoxOs::Win32, "C:\\Users\\box", "C:\\orq\\agent\\orq-agent.exe"),
        "paths": rt_json::to_value(&windows()),
        "tooling": { "pathPrepend": ["C:\\orq\\agent\\tools\\bin"], "env": {}, "nodeRequire": [] }
    }))
    .unwrap();
    let host_env = env(&[
        ("PATH", "/host/bin"),
        ("NODE_OPTIONS", "--require /host/preload.cjs"),
        ("CODEX_HOME", "/var/lib/orquester/daemon/agent-accounts/codex/a1/home"),
    ]);
    let built = build_box_provider_env(BuildBoxProviderEnvInput {
        host_env: &host_env,
        adapter: AgentAdapterId::Codex,
        box_: &box_,
        box_path: "C:\\Windows\\System32;C:\\Windows",
    });
    let var = |name: &str| built.env.get(name).map(String::as_str);
    assert_eq!(var("Path"), Some("C:\\orq\\agent\\tools\\bin;C:\\Windows\\System32;C:\\Windows"));
    assert_eq!(var("PATH"), None);
    assert_eq!(var("HOME"), None);
    assert_eq!(var("CODEX_HOME"), Some("C:\\orq\\var\\lib\\orquester\\daemon\\agent-accounts\\codex\\a1\\home"));
    assert_eq!(var("NODE_OPTIONS"), None);
    assert_eq!(var("DISABLE_AUTOUPDATER"), None, "Claude's own switch only");
    assert!(built.unset.iter().any(|unset| unset == "NODE_OPTIONS"));
}
