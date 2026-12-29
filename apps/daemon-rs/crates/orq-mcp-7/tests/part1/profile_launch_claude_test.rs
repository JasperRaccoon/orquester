//! Port of apps/daemon/src/agent-host/adapters/claude/profile-launch.test.ts
//!
//! Agent Profiles: what a Claude profile thread launches with (`profile_launch.rs`): the prepared section read through the manifest, the
//! account's carried runtime settings, the project's own skills and `.mcp.json`, the plugin switch-offs, and the 0600 launch files.
use crate::assert_matches_re;
use crate::support::Root;
use claude_sdk::SdkPluginConfig;
use orq_adapter_claude_2::agent_host::adapters::claude::profile_launch::{
    ClaudeProfileLaunch, ClaudeProfileLaunchContents, ClaudeProfileLaunchWhere, claude_profile_launch_files, load_claude_profile_launch,
    remove_claude_profile_launch_files, write_claude_profile_launch_files,
};
use orq_adapters_1::agent_host::adapters::profile_manifest::ProfileLaunchError;
use orq_agent_host_index_1::agent_host::boxes::testing::rooted_reads_box_connection;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_boxes_client_1::boxes::testing::{LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_remote_1::boxes::remote::fs::project_fs::BoxProjectFs;
use orq_mcp_7::session_profiles::preparers::claude_testing::{FIXTURE_SECRETS, FIXTURE_SETTINGS, make_claude_profile_fixture};
use orq_session_profiles_3::session_profiles::manifest::{PreparedManifestFor, write_prepared_manifest};
use orq_session_profiles_3::session_profiles::preparer::SessionProfilePreparer;
use orq_session_profiles_3::session_profiles::preparers::claude::ClaudePreparer;
use rt::fs::{MkdirOptions, RmOptions, sync as fs};
use rt::path::{basename, join};
use rt::testing::read_json;
use rt::{Result, json, sort};
use serde_json::{Map, Value, json};
use std::rc::Rc;

/// `writeFile(path, value)` with its directory: a text as it is, anything else as JSON.
fn write(path: &str, value: Value) {
    fs::mkdir(&join(&[path, ".."]), MkdirOptions::RECURSIVE).unwrap();
    let text = value.as_str().map_or_else(|| json::stringify(&value), str::to_owned);
    fs::write_file(path, text).unwrap();
}
fn private_dir(path: &str) {
    fs::mkdir(path, MkdirOptions::RECURSIVE.mode(0o700)).unwrap();
}

struct Setup {
    root: Root,
    prepared_dir: String,
    config_dir: String,
    cwd: String,
    where_: ClaudeProfileLaunchWhere,
    profile: HostThreadProfile,
}

async fn setup() -> Setup {
    let root = Root::new("orq-claude-profile-launch-", &[]);
    let fixture = make_claude_profile_fixture(&root.path, FIXTURE_SETTINGS).await.unwrap();
    let prepared_dir = root.join("prepared/v-1");
    private_dir(&prepared_dir);
    let section = ClaudePreparer.prepare(&fixture.context(&prepared_dir, &prepared_dir)).await.unwrap();
    let manifest = PreparedManifestFor {
        profile_id: "p1".into(),
        revision: "3".into(),
        account_key: "shared".into(),
        prepared_at: "2026-10-18T00:00:00.000Z".into(),
        fingerprint: None,
        agent_section: section,
        extra: Map::new(),
    };
    write_prepared_manifest(&prepared_dir, &manifest).await.unwrap();

    let config_dir = root.join("acc/home");
    let config = |file: &str| join(&[&config_dir, file]);
    write(
        &config("settings.json"),
        json!({
            "model": "opus",
            "env": {"TOKEN": "x"},
            "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "user hook"}]}]},
            "enabledPlugins": {"gplug@mkt": true},
            "deniedMcpServers": [{"serverName": "user-off"}, {"serverUrl": "https://evil/*"}],
            "disabledMcpjsonServers": ["off0"],
        }),
    );
    write(&config("plugins/installed_plugins.json"), json!({"version": 2, "plugins": {"gplug@mkt": [], "other@mkt": []}}));
    let home = root.join("home");
    let cwd = join(&[&home, "work", "proj"]);
    let mut projects = Map::new();
    projects.insert(cwd.clone(), json!({"disabledMcpjsonServers": ["off2"]}));
    write(&config(".claude.json"), json!({"mcpServers": {"usermcp": {"command": "u"}}, "projects": projects}));
    let project = |file: &str| join(&[&cwd, file]);
    write(
        &project(".mcp.json"),
        json!({"mcpServers": {
            "projmcp": {"command": "p"},
            "off0": {"command": "o"},
            "off1": {"command": "o"},
            "off2": {"command": "o"},
            "search": {"command": "project-version"},
        }}),
    );
    write(&project(".claude/settings.json"), json!({"enabledPlugins": {"projplug@mkt": true}, "disabledMcpjsonServers": ["off1"]}));
    write(&project(".claude/skills/proj-skill/SKILL.md"), json!("---\nname: proj-skill\n---\nx\n"));
    write(&project(".claude/commands/proj-cmd.md"), json!("x"));
    write(&join(&[&home, ".claude/skills/home-skill/SKILL.md"]), json!("---\nname: home-skill\n---\nx\n"));

    let where_ = ClaudeProfileLaunchWhere { claude_json: config(".claude.json"), config_dir: config_dir.clone(), home, project_fs: None };
    let profile = HostThreadProfile { profile_id: "p1".into(), revision: "3".into(), prepared_dir: prepared_dir.clone() };
    Setup { root, prepared_dir, config_dir, cwd, where_, profile }
}

impl Setup {
    async fn load_as(&self, profile: &HostThreadProfile) -> Result<Option<ClaudeProfileLaunch>> {
        load_claude_profile_launch(Some(profile), &self.cwd, &self.where_).await
    }
    async fn load(&self) -> ClaudeProfileLaunch {
        self.load_as(&self.profile).await.unwrap().expect("a profile launch")
    }
    /// Changes the manifest's section in place.
    fn edit_section(&self, key: &str, value: Value) {
        let path = join(&[&self.prepared_dir, "manifest.json"]);
        let mut manifest = json::parse(&fs::read_file_to_string(&path).unwrap()).unwrap();
        manifest["agentSection"][key] = value;
        fs::write_file(&path, json::stringify(&manifest)).unwrap();
    }
}

/// The message of a start refused with a `ProfileLaunchError`.
fn refusal<T>(outcome: Result<T>) -> String {
    let Err(error) = outcome else { panic!("the start was not refused") };
    error.downcast_ref::<ProfileLaunchError>().unwrap_or_else(|| panic!("not a ProfileLaunchError: {error:?}")).message.clone()
}
fn server_names(launch: &ClaudeProfileLaunch) -> Vec<&str> {
    launch.mcp_servers.keys().map(String::as_str).collect()
}
const SKILLS: [&str; 7] =
    ["dev-kit:review", "dev-kit:git:pr", "toolbox:fmt", "toolbox:lint", "workflow-authoring", "proj-cmd", "proj-skill"];

// loadClaudeProfileLaunch

/// is null for a Global thread, without reading anything
#[rt::test]
async fn is_none_for_a_global_thread() {
    let where_ =
        ClaudeProfileLaunchWhere { config_dir: "/x".into(), claude_json: "/x/.claude.json".into(), home: "/x".into(), project_fs: None };
    assert_eq!(load_claude_profile_launch(None, "/nowhere", &where_).await.unwrap(), None);
}

/// assembles the launch from the prepared dir, the account and the project
#[rt::test]
async fn assembles_the_launch() {
    let setup = setup().await;
    let launch = setup.load().await;
    assert_eq!(
        launch.plugins,
        [
            SdkPluginConfig::local(join(&[&setup.prepared_dir, "plugin"])),
            SdkPluginConfig { skip_mcp_discovery: Some(true), ..SdkPluginConfig::local(join(&[&setup.prepared_dir, "plugins", "pl1"])) },
        ]
    );
    // The prepared allow-list plus the project's own commands and skills (not the home's).
    assert_eq!(launch.skills.as_deref().unwrap(), SKILLS);
    assert_eq!(launch.instructions, "Be brief.");
    assert_eq!(json::to_value(&launch.hooks["Stop"]), json!([{"hooks": [{"type": "command", "command": "echo stop"}]}]));
    assert!(!launch.disable_workflows);
    assert_eq!(launch.disable_builtin_tools, None, "built-in tools stay on unless the section turns them off");
    // Runtime settings carried; item keys (hooks, enabledPlugins) and serverName denials dropped.
    assert_eq!(
        Value::Object(launch.carried_settings.clone()),
        json!({
            "model": "opus",
            "env": {"TOKEN": "x"},
            "deniedMcpServers": [{"serverUrl": "https://evil/*"}],
            "disabledMcpjsonServers": ["off0"],
        })
    );
    assert_eq!(launch.disabled_plugin_ids, ["gplug@mkt", "other@mkt", "projplug@mkt"]);
    // The project's servers minus every disabled list, then the profile's (which win a name).
    assert_eq!(server_names(&launch), ["projmcp", "search", "docs", "plugin:toolbox:db"]);
    assert_eq!(launch.mcp_servers["search"]["env"]["API_KEY"], FIXTURE_SECRETS.env);
    assert!(!launch.mcp_servers.contains_key("usermcp"), "user-scope servers stay out");
}

/// boxes: reads a box project's files in its box — the host directory is an empty stub
#[rt::test]
async fn reads_a_box_projects_files_in_its_box() {
    let mut setup = setup().await;
    // The project lives in the box: its files move under the box's root, the host keeps a stub.
    let box_root = setup.root.join("box");
    let in_box = join(&[&box_root, &setup.cwd]);
    fs::mkdir(&join(&[&in_box, ".."]), MkdirOptions::RECURSIVE).unwrap();
    fs::rename(&setup.cwd, &in_box).unwrap();
    fs::mkdir(&setup.cwd, MkdirOptions::RECURSIVE).unwrap();

    let from_stub = setup.load().await;
    assert!(!from_stub.mcp_servers.contains_key("projmcp"), "the stub has no .mcp.json");
    assert!(!from_stub.skills.unwrap().iter().any(|skill| skill == "proj-skill"));

    let connection = rooted_reads_box_connection(local_box_connection(LocalBoxConnectionOptions::default()), &box_root);
    setup.where_.project_fs = Some(Rc::new(BoxProjectFs::new(connection)));
    let launch = setup.load().await;
    // Exactly what the same files give on this machine (the test above).
    assert_eq!(launch.skills.as_deref().unwrap(), SKILLS);
    assert_eq!(launch.disabled_plugin_ids, ["gplug@mkt", "other@mkt", "projplug@mkt"]);
    assert_eq!(server_names(&launch), ["projmcp", "search", "docs", "plugin:toolbox:db"]);
}

/// tolerates a missing or invalid user settings.json
#[rt::test]
async fn tolerates_a_missing_or_invalid_user_settings_json() {
    let setup = setup().await;
    let settings = join(&[&setup.config_dir, "settings.json"]);
    fs::write_file(&settings, "{ not json").unwrap();
    assert_eq!(setup.load().await.carried_settings, Map::new());
    fs::rm(&settings, RmOptions::default()).unwrap();
    assert_eq!(setup.load().await.carried_settings, Map::new());
}

/// fails the start for a missing manifest, another revision, or a missing prepared file
#[rt::test]
async fn fails_the_start_for_what_cannot_be_launched_from() {
    let setup = setup().await;
    let other_revision = HostThreadProfile { revision: "4".into(), ..setup.profile.clone() };
    assert_matches_re!(refusal(setup.load_as(&other_revision).await), "another version");
    let elsewhere = HostThreadProfile { prepared_dir: join(&[&setup.prepared_dir, "nope"]), ..setup.profile.clone() };
    assert_matches_re!(refusal(setup.load_as(&elsewhere).await), "manifest is missing");
    fs::rm(&join(&[&setup.prepared_dir, "mcp-servers.json"]), RmOptions::default()).unwrap();
    assert_matches_re!(refusal(setup.load_as(&setup.profile).await), "MCP server file is missing");
}

/// a profile without built-in tools lifts no project or ancestor .mcp.json server, only its own
#[rt::test]
async fn a_profile_without_builtin_tools_lifts_only_its_own_servers() {
    let setup = setup().await;
    // An ancestor's `.mcp.json` (the daemon user's `~/.mcp.json` above a `~/.orquester` appdir).
    write(&setup.root.join(".mcp.json"), json!({"mcpServers": {"ancestor": {"command": "a"}}}));
    let plain = setup.load().await;
    assert!(plain.mcp_servers.contains_key("ancestor"), "a user profile keeps the project walk");
    setup.edit_section("disableBuiltinTools", json!(true));
    let launch = setup.load().await;
    assert_eq!(launch.disable_builtin_tools, Some(true));
    let mut names = server_names(&launch);
    sort::sort(&mut names);
    assert_eq!(names, ["docs", "plugin:toolbox:db", "search"]);
    assert_eq!(launch.mcp_servers["search"]["env"]["API_KEY"], FIXTURE_SECRETS.env, "the profile's own server");
}

/// refuses a section path that leaves the prepared dir
#[rt::test]
async fn refuses_a_section_path_that_leaves_the_prepared_dir() {
    let setup = setup().await;
    setup.root.write("escape.md", "outside instructions");
    setup.edit_section("instructionsFile", json!("../../escape.md"));
    refusal(setup.load_as(&setup.profile).await);
}

// Claude profile launch files

fn mode(path: &str) -> i64 {
    fs::lstat(path).unwrap().mode & 0o777
}
fn contents(settings: Value, mcp_config: Option<Value>) -> ClaudeProfileLaunchContents {
    let doc = |value: Value| value.as_object().unwrap().clone();
    ClaudeProfileLaunchContents { settings: doc(settings), mcp_config: mcp_config.map(doc) }
}

/// are 0600 in a 0700 per-thread dir, replaced on rewrite and removed whole
#[rt::test]
async fn launch_files_are_private_replaced_and_removed_whole() {
    let root = Root::new("orq-claude-profile-files-", &[]);
    let files = claude_profile_launch_files(&root.path, "thread-1");
    let first = contents(json!({"a": 1}), Some(json!({"mcpServers": {"s": {"env": {"K": "v"}}}})));
    write_claude_profile_launch_files(&files, &first).await.unwrap();
    assert_eq!(mode(&files.dir), 0o700);
    assert_eq!(mode(&files.settings), 0o600);
    assert_eq!(mode(&files.mcp_config), 0o600);
    assert_eq!(read_json(&files.settings), json!({"a": 1}));

    write_claude_profile_launch_files(&files, &contents(json!({"b": 2}), None)).await.unwrap();
    assert_eq!(read_json(&files.settings), json!({"b": 2}));
    assert!(fs::stat(&files.mcp_config).is_err(), "a launch without servers leaves no stale MCP file");

    remove_claude_profile_launch_files(&files).await;
    assert!(fs::stat(&files.dir).is_err());
    remove_claude_profile_launch_files(&files).await;
}

/// a write that fails leaves no temp file with the secrets
#[rt::test]
async fn a_launch_file_write_that_fails_leaves_no_temp_file() {
    let root = Root::new("orq-claude-profile-files-", &[]);
    let files = claude_profile_launch_files(&root.path, "thread-1");
    fs::mkdir(&files.settings, MkdirOptions::RECURSIVE.mode(0o700)).unwrap();
    assert!(write_claude_profile_launch_files(&files, &contents(json!({"secret": 1}), None)).await.is_err());
    assert_eq!(fs::readdir(&files.dir).unwrap(), [basename(&files.settings)]);
}

/// create their 0700 parent and refuse one that is not a private, real directory of this user
#[rt::test]
async fn launch_files_refuse_a_parent_that_is_not_private_and_real() {
    let secret = contents(json!({"secret": 1}), None);
    // A fresh tmp dir: the shared `claude-profile-launch` parent is created 0700.
    let root = Root::new("orq-claude-profile-files-", &[]);
    let files = claude_profile_launch_files(&root.path, "thread-1");
    write_claude_profile_launch_files(&files, &contents(json!({"a": 1}), None)).await.unwrap();
    assert_eq!(mode(&root.join("claude-profile-launch")), 0o700);

    // A parent someone else could read or plant in (a shared TMPDIR): refused, nothing written.
    let loose = Root::new("orq-claude-profile-files-", &["claude-profile-launch"]);
    fs::chmod(&loose.join("claude-profile-launch"), 0o755).unwrap();
    let loose_files = claude_profile_launch_files(&loose.path, "thread-1");
    refusal(write_claude_profile_launch_files(&loose_files, &secret).await);
    assert!(fs::lstat(&loose_files.dir).is_err(), "no per-thread dir in a loose parent");

    // A parent that is a symlink (to a dir the attacker reads): refused, the target stays empty.
    let linked = Root::new("orq-claude-profile-files-", &[]);
    let target = linked.join("elsewhere");
    private_dir(&target);
    fs::symlink(&target, &linked.join("claude-profile-launch")).unwrap();
    refusal(write_claude_profile_launch_files(&claude_profile_launch_files(&linked.path, "thread-1"), &secret).await);
    assert!(fs::readdir(&target).unwrap().is_empty());

    // A per-thread dir planted as a symlink inside a private parent: refused too.
    let planted = Root::new("orq-claude-profile-files-", &[]);
    private_dir(&planted.join("claude-profile-launch"));
    let planted_target = planted.join("target");
    private_dir(&planted_target);
    fs::symlink(&planted_target, &planted.join("claude-profile-launch/thread-1")).unwrap();
    refusal(write_claude_profile_launch_files(&claude_profile_launch_files(&planted.path, "thread-1"), &secret).await);
    assert!(fs::readdir(&planted_target).unwrap().is_empty());
}
