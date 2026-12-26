//! Port of apps/daemon/src/agent-host/adapters/claude/settings-env.test.ts
//!
//! `claude_settings_envs` and the two values read from it: which settings files the CLI applies, in which order: the local file at the
//! repository's main checkout (a worktree's included), a leftover one in the cwd under it, the user's at the flag tier in a profile chat;
//! and, for a box chat (Ephemeral AI VMs §8.5), the project's files read through the box's filesystem while the user file stays the host
//! account home's.
use super::*;
use async_trait::async_trait;
use bytes::Bytes;
use indexmap::IndexMap;
use orq_boxes_remote_1::boxes::remote::fs::project_fs::{ProjectFsDirEntry, ProjectFsStat};
use rt::Error;
use rt::process::{ExecFileOptions, exec_file};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

/// A read-only filesystem holding independent file bytes and directory entries.
struct MapFs {
    files: IndexMap<String, String>,
    directories: Vec<String>,
}
fn map_fs(files: &[(String, Value)], directories: &[String]) -> Rc<dyn ClaudeNamesFs> {
    Rc::new(MapFs { files: files.iter().map(|(path, value)| (path.clone(), value.to_string())).collect(), directories: directories.to_vec() })
}
#[async_trait(?Send)]
impl ClaudeNamesFs for MapFs {
    async fn stat(&self, path: &str, _: ProjectFsStatOptions) -> Result<Option<ProjectFsStat>> {
        let stat = |kind, size| ProjectFsStat { kind, size, mtime_ms: 0.0, mode: 0, identity: None };
        if self.directories.iter().any(|directory| directory == path) {
            return Ok(Some(stat(ProjectFsEntryKind::Dir, 0)));
        }
        Ok(self.files.get(path).map(|text| stat(ProjectFsEntryKind::File, text.len() as i64)))
    }
    async fn readdir(&self, _: &str) -> Result<Vec<ProjectFsDirEntry>> {
        Ok(vec![])
    }
    async fn read(&self, path: &str, _: ProjectFsBoundedReadOptions) -> Result<Bytes> {
        let text = self.files.get(path).ok_or_else(|| Error::new(format!("ENOENT: {path}")).with_code("ENOENT"))?;
        Ok(Bytes::from(text.clone()))
    }
}

fn temp_root() -> TempDir {
    temp_dir("orq-claude-settings-")
}
fn mkdir(root: &TempDir, relative: &str) -> String {
    let path = root.join(relative);
    fs::sync::mkdir(&path, fs::MkdirOptions::RECURSIVE).unwrap();
    path
}
/// `writeSettings(join(root, dir), file, env)`.
fn write_settings(root: &TempDir, dir: &str, file: &str, env: Value) {
    root.write(&join(&[dir, ".claude", file]), json!({ "env": env }).to_string());
}
async fn git(cwd: &str, args: &[&str]) {
    let args = [&["-c", "init.defaultBranch=main"], args].concat();
    exec_file("git", &args, ExecFileOptions { cwd: Some(cwd.into()), ..Default::default() }).await.unwrap();
}
fn env_of(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
}
/// `{ CLAUDE_CONFIG_DIR: home }`.
fn config_dir(home: &str) -> Env {
    env_of(&[("CLAUDE_CONFIG_DIR", home)])
}

/// a box chat reads the project's settings in the box and the user's on the host
#[rt::test]
async fn a_box_chat_reads_the_projects_settings_in_the_box_and_the_users_on_the_host() {
    let home = temp_root();
    home.write("settings.json", json!({ "env": { "NODE_OPTIONS": "--user", "ENABLE_TOOL_SEARCH": "false" } }).to_string());
    let project = "/var/lib/orquester/workspaces/ws/boxproj";
    let file = (join(&[project, ".claude", "settings.json"]), json!({ "env": { "NODE_OPTIONS": "--from-box-project" } }));

    let mut input = ClaudeSettingsEnvsInput::new(config_dir(&home), project, ClaudeSettingsSources::Global);
    input.project_fs = Some(map_fs(&[file], &[]));
    let envs = claude_settings_envs(input).await;

    // user < project < local: the box's project file wins over the host user file.
    assert_eq!(claude_settings_node_options(&envs).as_deref(), Some("--from-box-project"));
    assert_eq!(claude_tool_search_setting(&envs, &Env::new()).as_deref(), Some("false"), "the host account's user-only value still loads");
}

/// ENABLE_TOOL_SEARCH: local over project over user over the process env
#[rt::test]
async fn enable_tool_search_local_over_project_over_user_over_the_process_env() {
    let root = temp_root();
    let home = mkdir(&root, "home");
    let project = mkdir(&root, "proj");
    let setting = async |process_env: &[(&str, &str)]| {
        let envs = claude_settings_envs(ClaudeSettingsEnvsInput::new(config_dir(&home), &project, ClaudeSettingsSources::Global)).await;
        (claude_settings_node_options(&envs), claude_tool_search_setting(&envs, &env_of(process_env)))
    };
    let is = |node_options: Option<&str>, tool_search: Option<&str>| (node_options.map(String::from), tool_search.map(String::from));

    assert_eq!(setting(&[]).await, is(None, None));
    assert_eq!(setting(&[("ENABLE_TOOL_SEARCH", "auto")]).await, is(None, Some("auto")));

    root.write("home/settings.json", json!({ "env": { "NODE_OPTIONS": "--user", "ENABLE_TOOL_SEARCH": "auto" } }).to_string());
    assert_eq!(setting(&[("ENABLE_TOOL_SEARCH", "false")]).await, is(Some("--user"), Some("auto")));

    write_settings(&root, "proj", "settings.json", json!({ "NODE_OPTIONS": "--project", "ENABLE_TOOL_SEARCH": "false" }));
    assert_eq!(setting(&[]).await, is(Some("--project"), Some("false")));

    write_settings(&root, "proj", "settings.local.json", json!({ "NODE_OPTIONS": "--local", "ENABLE_TOOL_SEARCH": "auto:30" }));
    assert_eq!(setting(&[]).await, is(Some("--local"), Some("auto:30")));

    // An unknown value must not trigger the adapter's auto-mode override.
    write_settings(&root, "proj", "settings.local.json", json!({ "NODE_OPTIONS": "--local", "ENABLE_TOOL_SEARCH": false }));
    assert_eq!(setting(&[("ENABLE_TOOL_SEARCH", "auto")]).await, is(Some("--local"), None));
}

/// ENABLE_TOOL_SEARCH in a profile chat: the carried user value wins; an isolated one reads the user's only
#[rt::test]
async fn enable_tool_search_in_a_profile_chat_the_carried_user_value_wins() {
    let root = temp_root();
    let home = mkdir(&root, "home");
    let project = root.join("proj");
    root.write("home/settings.json", json!({ "env": { "NODE_OPTIONS": "--user", "ENABLE_TOOL_SEARCH": "auto" } }).to_string());
    write_settings(&root, "proj", "settings.local.json", json!({ "NODE_OPTIONS": "--local", "ENABLE_TOOL_SEARCH": "false" }));
    for sources in [ClaudeSettingsSources::Profile, ClaudeSettingsSources::Isolated] {
        let loaded = claude_settings_envs(ClaudeSettingsEnvsInput::new(config_dir(&home), &project, sources)).await;
        assert_eq!(claude_tool_search_setting(&loaded, &Env::new()).as_deref(), Some("auto"), "{sources:?}");
        assert_eq!(claude_settings_node_options(&loaded).as_deref(), Some("--user"), "{sources:?}");
    }

    root.write("home/settings.json", json!({ "env": {} }).to_string());
    write_settings(&root, "proj", "settings.json", json!({ "NODE_OPTIONS": "--project" }));
    let isolated = claude_settings_envs(ClaudeSettingsEnvsInput::new(config_dir(&home), &project, ClaudeSettingsSources::Isolated)).await;
    assert_eq!(claude_tool_search_setting(&isolated, &Env::new()), None, "no project or local file loads");
    assert_eq!(claude_settings_node_options(&isolated), None);
}

/// The tool-search setting of a Global chat in `cwd`, for a user whose home is `home`.
async fn setting(config: &str, cwd: &str, home: &str) -> Option<String> {
    let mut input = ClaudeSettingsEnvsInput::new(config_dir(config), cwd, ClaudeSettingsSources::Global);
    input.home = Some(home.into());
    claude_tool_search_setting(&claude_settings_envs(input).await, &Env::new())
}

/// the local file is read at the repository root, over one left in a subdirectory cwd
#[rt::test]
async fn the_local_file_is_read_at_the_repository_root_over_one_left_in_a_subdirectory_cwd() {
    let root = temp_root();
    let home = mkdir(&root, "home");
    let sub = mkdir(&root, "repo/packages/app");
    git(&root.join("repo"), &["init", "-q"]).await;

    // The project file is the cwd's, not the root's.
    write_settings(&root, "repo", "settings.json", json!({ "ENABLE_TOOL_SEARCH": "auto" }));
    assert_eq!(setting(&home, &sub, &home).await, None);

    // A leftover local file in the cwd still applies...
    write_settings(&root, "repo/packages/app", "settings.local.json", json!({ "ENABLE_TOOL_SEARCH": "auto" }));
    assert_eq!(setting(&home, &sub, &home).await.as_deref(), Some("auto"));
    // ...under the root's.
    write_settings(&root, "repo", "settings.local.json", json!({ "ENABLE_TOOL_SEARCH": "false" }));
    assert_eq!(setting(&home, &sub, &home).await.as_deref(), Some("false"));
}

/// a worktree's local file is its main checkout's
#[rt::test]
async fn a_worktrees_local_file_is_its_main_checkouts() {
    let root = temp_root();
    let home = mkdir(&root, "home");
    let main = mkdir(&root, "main");
    let worktree = root.join("wt");
    git(&main, &["init", "-q"]).await;
    git(&main, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "init"]).await;
    git(&main, &["worktree", "add", "-q", &worktree]).await;

    write_settings(&root, "main", "settings.local.json", json!({ "ENABLE_TOOL_SEARCH": "auto" }));
    assert_eq!(setting(&home, &worktree, &home).await.as_deref(), Some("auto"));
    let src = mkdir(&root, "wt/src");
    assert_eq!(setting(&home, &src, &home).await.as_deref(), Some("auto"), "from a subdirectory of the worktree too");

    // A .git file that does not point back at the worktree keeps the worktree itself.
    let forged = mkdir(&root, "forged");
    root.write("forged/.git", format!("gitdir: {}\n", join(&[&main, ".git", "worktrees", "wt"])));
    assert_eq!(setting(&home, &forged, &home).await, None);
}

/// a repository rooted at the home keeps its local file in the cwd
#[rt::test]
async fn a_repository_rooted_at_the_home_keeps_its_local_file_in_the_cwd() {
    let home = temp_root();
    let cwd = mkdir(&home, "proj");
    git(&home, &["init", "-q"]).await;
    write_settings(&home, "", "settings.local.json", json!({ "ENABLE_TOOL_SEARCH": "auto" }));
    let config = home.join(".claude");

    assert_eq!(setting(&config, &cwd, &home).await, None);
    // Elsewhere the same root is used.
    assert_eq!(setting(&config, &cwd, "/nonexistent-home").await.as_deref(), Some("auto"));
}

/// a box chat reads the root local file on POSIX and the cwd local file on Windows
#[rt::test]
async fn a_box_chat_reads_the_root_local_file_on_posix_and_the_cwd_local_file_on_windows() {
    let repo = "/var/lib/orquester/workspaces/ws/boxproj";
    let cwd = join(&[repo, "app"]);
    let files = [
        (join(&[repo, ".claude", "settings.local.json"]), json!({ "env": { "ENABLE_TOOL_SEARCH": "auto" } })),
        (join(&[&cwd, ".claude", "settings.local.json"]), json!({ "env": { "ENABLE_TOOL_SEARCH": "false" } })),
    ];
    let the_box = map_fs(&files, &[join(&[repo, ".git"])]);
    for (platform, expected) in [("linux", "auto"), ("win32", "false")] {
        let mut input = ClaudeSettingsEnvsInput::new(config_dir("/nonexistent-config"), &cwd, ClaudeSettingsSources::Global);
        input.project_fs = Some(the_box.clone());
        input.platform = Some(platform.into());
        let envs = claude_settings_envs(input).await;
        assert_eq!(claude_tool_search_setting(&envs, &Env::new()).as_deref(), Some(expected), "{platform}");
    }
}
