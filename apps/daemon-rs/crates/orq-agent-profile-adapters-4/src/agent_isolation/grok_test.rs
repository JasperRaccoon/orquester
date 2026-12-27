//! Port of apps/daemon/src/agent-isolation/grok.test.ts
use crate::agent_profile::adapters::grok::toml_patch::parse_toml;
use orq_adapter_codex_3::agent_isolation::grok::{
    GrokDiscoveredPluginNamesOptions, GrokProfileConfigInput, GrokSkillIgnoreListOptions, grok_discovered_plugin_names, grok_skill_ignore_list,
    parse_plugin_names, render_grok_profile_config_toml,
};
use rt::fs::{self, MkdirOptions};
use rt::json::Value;
use rt::path::join;
use rt::testing::{TempDir, fixture_path, temp_dir};
use rt::{Env, os, process};
use serde_json::json;

const USER_ROOTS: [&str; 4] = ["~/.claude/skills", "~/.agents/skills", "~/.agents/commands", "~/.claude/commands"];

// grokSkillIgnoreList

struct IgnoreFixture {
    _dir: TempDir,
    root: String,
    home: String,
    shared: String,
}

async fn ignore_fixture() -> IgnoreFixture {
    let dir = temp_dir("grok-ignore-");
    let root = fs::realpath(&dir).await.unwrap();
    let at = |path: &str| join(&[&root, path]);
    let mkdir = async |path: &str| fs::mkdir(&at(path), MkdirOptions::RECURSIVE).await.map(drop).unwrap();
    let link = async |target: &str, path: &str| fs::symlink(&at(target), &at(path)).await.unwrap();
    let write = async |path: &str| fs::write_file(&at(path), "x").await.unwrap();
    mkdir("shared-skills/linked-a").await;
    mkdir("shared-skills/linked-b").await;
    // ~/.claude/skills: a real dir, a symlinked dir, a dangling link.
    mkdir("home/.claude/skills/real-one").await;
    link("shared-skills/linked-a", "home/.claude/skills/linked-a").await;
    link("gone", "home/.claude/skills/dangling").await;
    // ~/.agents/skills is itself a symlink to a directory with one linked entry.
    mkdir("agents-skills-real").await;
    link("shared-skills/linked-b", "agents-skills-real/linked-b").await;
    write("agents-skills-real/README.md").await;
    mkdir("home/.agents").await;
    link("agents-skills-real", "home/.agents/skills").await;
    // ~/.claude/commands: a real command file and a symlinked one; ~/.agents/commands: a symlinked one.
    mkdir("shared-skills/cmds").await;
    write("shared-skills/cmds/linked-cmd.md").await;
    write("shared-skills/cmds/agents-cmd.md").await;
    mkdir("home/.claude/commands").await;
    write("home/.claude/commands/plain.md").await;
    link("shared-skills/cmds/linked-cmd.md", "home/.claude/commands/linked-cmd.md").await;
    mkdir("home/.agents/commands").await;
    link("shared-skills/cmds/agents-cmd.md", "home/.agents/commands/agents-cmd.md").await;
    IgnoreFixture { home: at("home"), shared: at("shared-skills"), root, _dir: dir }
}

fn ignoring(home: &str, grok_home: &str, hide_bundled: bool) -> GrokSkillIgnoreListOptions {
    GrokSkillIgnoreListOptions { home: home.to_owned(), grok_home: grok_home.to_owned(), hide_bundled }
}

/// lists the user skill and command roots, every entry by absolute path, and each symlinked entry's target
#[rt::test]
async fn lists_the_user_roots_every_entry_and_each_symlinks_target() {
    let IgnoreFixture { root, home, shared, _dir } = ignore_fixture().await;
    let list = grok_skill_ignore_list(&ignoring(&home, &join(&[&root, "grok-home"]), false)).await;
    let entries = [
        join(&[&home, ".claude/skills/dangling"]),
        join(&[&home, ".claude/skills/linked-a"]),
        join(&[&shared, "linked-a"]),
        join(&[&home, ".claude/skills/real-one"]),
        join(&[&root, "agents-skills-real"]),
        join(&[&home, ".agents/skills/README.md"]),
        join(&[&home, ".agents/skills/linked-b"]),
        join(&[&shared, "linked-b"]),
        join(&[&home, ".claude/commands/linked-cmd.md"]),
        join(&[&shared, "cmds/linked-cmd.md"]),
        join(&[&home, ".claude/commands/plain.md"]),
        join(&[&home, ".agents/commands/agents-cmd.md"]),
        join(&[&shared, "cmds/agents-cmd.md"]),
    ];
    assert_eq!(list, [USER_ROOTS.map(str::to_owned).as_slice(), &entries].concat());
}

/// adds <grokHome>/bundled/skills when hiding built-ins
#[rt::test]
async fn adds_the_bundled_skills_when_hiding_built_ins() {
    let fixture = ignore_fixture().await;
    let list = grok_skill_ignore_list(&ignoring(&fixture.home, "/g", true)).await;
    assert!(list.iter().any(|entry| entry == "/g/bundled/skills"));
}

/// tolerates a home without either directory
#[rt::test]
async fn tolerates_a_home_without_either_directory() {
    let dir = temp_dir("grok-ignore-");
    assert_eq!(grok_skill_ignore_list(&ignoring(&dir.join("empty-home"), "/g", false)).await, USER_ROOTS);
}

// grokDiscoveredPluginNames

fn fake_inspect(env: &[(&str, &str)]) -> GrokDiscoveredPluginNamesOptions {
    let mut child_env = Env::default();
    for (key, value) in env {
        child_env.insert(key.to_string(), value.to_string());
    }
    let fake = fixture_path("agent-isolation/testing/fake-grok-inspect.mjs");
    GrokDiscoveredPluginNamesOptions {
        grok_bin: process::node_path(),
        args: Some(vec![fake, "inspect".to_owned(), "--json".to_owned()]),
        cwd: os::tmpdir(),
        timeout_ms: Some(60_000),
        env: child_env,
    }
}

/// runs inspect with the given env and cwd and returns the exact plugin names
#[rt::test]
async fn runs_inspect_with_the_env_and_cwd_and_returns_the_names() {
    let path = process::env()["PATH"].clone();
    let result = grok_discovered_plugin_names(fake_inspect(&[("PATH", &path), ("GROK_HOME", "/profile/grok home")])).await;
    assert_eq!(result, Ok(vec!["/profile/grok home".to_owned(), os::tmpdir()]));
}

/// parses a real-shaped report
#[test]
fn parses_a_real_shaped_report() {
    let report = json!({ "plugins": [{ "name": "hookify", "enabled": true }, { "name": " spaced " }, { "name": "hookify" }, { "nope": 1 }] });
    assert_eq!(parse_plugin_names(&report.to_string()), Ok(vec!["hookify".to_owned(), " spaced ".to_owned()]));
}

/// answers an error result on a non-zero exit, with the stderr tail
#[rt::test]
async fn answers_an_error_on_a_non_zero_exit_with_the_stderr_tail() {
    let error = grok_discovered_plugin_names(fake_inspect(&[("FAKE_GROK_EXIT", "3")])).await.unwrap_err();
    assert!(error.contains("exited with code 3: boom"), "{error}");
}

/// answers an error result on a deadline and kills the child
#[rt::test]
async fn answers_an_error_on_a_deadline_and_kills_the_child() {
    let options = GrokDiscoveredPluginNamesOptions { timeout_ms: Some(300), ..fake_inspect(&[("FAKE_GROK_HANG", "1")]) };
    let error = grok_discovered_plugin_names(options).await.unwrap_err();
    assert!(error.contains("timed out"), "{error}");
}

/// answers an error result for a binary that cannot start
#[rt::test]
async fn answers_an_error_for_a_binary_that_cannot_start() {
    let options = GrokDiscoveredPluginNamesOptions { grok_bin: "/nonexistent/grok".to_owned(), args: None, ..fake_inspect(&[]) };
    assert!(grok_discovered_plugin_names(options).await.is_err());
}

/// answers an error result for output that is not a report
#[test]
fn answers_an_error_for_output_that_is_not_a_report() {
    for output in ["not json", "[]", r#"{"plugins": {}}"#] {
        assert!(parse_plugin_names(output).is_err(), "{output}");
    }
    assert_eq!(parse_plugin_names(r#"{"skills": []}"#), Ok(Vec::new()));
}

// renderGrokProfileConfigToml

fn rendered(input: &GrokProfileConfigInput) -> Value {
    parse_toml(&render_grok_profile_config_toml(input).unwrap()).unwrap().to_json().unwrap().into()
}

/// renders isolated native settings while carrying runtime policy
#[test]
fn renders_isolated_native_settings_while_carrying_runtime_policy() {
    let carried_over = parse_toml(
        r#"
disabled_mcp_servers = ["x"]

[cli]
auto_update = true
installer = "npm"

[ui]
yolo = false

[mcp_servers.global]
command = "global"

[plugins]
enabled = ["hookify"]

[compat.claude]
hooks = true
"#,
    );
    let servers = json!({ "jira-mcp": { "command": "jira", "args": ["--stdio"], "env": { "TOKEN_FILE": "/t" } } });
    let input = GrokProfileConfigInput {
        carried_over: carried_over.unwrap(),
        mcp_servers: servers.as_object().unwrap().clone().into(),
        skills_ignore: ["~/.claude/skills", "/home/u/.claude/skills/pdf"].map(str::to_owned).into(),
        plugins_disabled: ["hookify", "feature-dev"].map(str::to_owned).into(),
    };
    let expected = json!({
        "cli": { "auto_update": false, "installer": "npm", "use_leader": false },
        "ui": { "yolo": false },
        "compat": {
            "claude": { "skills": true, "rules": false, "agents": false, "mcps": false, "hooks": false },
            "cursor": { "skills": false, "rules": false, "agents": false, "mcps": false, "hooks": false }
        },
        "skills": { "ignore": ["~/.claude/skills", "/home/u/.claude/skills/pdf"] },
        "plugins": { "disabled": ["hookify", "feature-dev"] },
        "mcp_servers": servers
    });
    assert_eq!(rendered(&input), expected);
}

/// writes empty exclusion lists and no MCP servers for an empty profile
#[test]
fn writes_empty_exclusion_lists_and_no_mcp_servers_for_an_empty_profile() {
    let carried_over = json!({ "mcp_servers": { "global": { "command": "global" } } });
    let carried_over = carried_over.as_object().unwrap().clone().into();
    let doc = rendered(&GrokProfileConfigInput { carried_over, ..Default::default() });
    assert_eq!(doc["skills"], json!({ "ignore": [] }));
    assert_eq!(doc["plugins"], json!({ "disabled": [] }));
    assert_eq!(doc.get("mcp_servers").cloned().unwrap_or_else(|| json!({})), json!({}));
    assert_eq!(doc["cli"], json!({ "auto_update": false, "use_leader": false }));
}
