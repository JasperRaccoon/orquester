//! Port of apps/daemon/src/agent-host/adapters/claude/settings-env.ts
//!
//! Claude adapter: the `env` a chat's settings files hand the CLI, read the way Claude Code 2.1.307 reads them, for the two keys the launch
//! must see before the CLI does (`launch.rs`): `NODE_OPTIONS` (the flag-tier value replaces theirs, so theirs goes first) and
//! `ENABLE_TOOL_SEARCH` (an auto mode is switched to `true` at the flag tier).
//!
//! Claude Code applies settings `env` over the process env, per key, highest source first: flag (`--settings`), local, project, user. Where it
//! reads them:
//! - user: `<CLAUDE_CONFIG_DIR>/settings.json`;
//! - project: `<cwd>/.claude/settings.json`;
//! - local: `<root>/.claude/settings.local.json`, where `root` is the main checkout of the cwd's git repository (a worktree's `.git` file → its
//!   gitdir → `commondir`). It stays the cwd on Windows, outside a repository, when the root is the cwd or the home, and when the root, its
//!   `.git` or its `.claude` is not owned by the CLI's user. When `root` is not the cwd, a `settings.local.json` an older Claude Code left in
//!   the cwd still applies, under the root's.
//!
//! A profile chat carries the user's settings at the flag tier instead (`profile_launch.rs`), so the user's env wins there; a managed profile
//! without built-in tools loads no settings file at all.
//!
//! Box chats read the project's files in the box (`project_fs`). The ownership and home checks of the local file's root are the CLI's own
//! process facts, which only this machine can answer; in a box the root is kept when it has a `.git`.
use orq_adapter_claude_4::agent_host::adapters::claude::config_dir::claude_config_dir;
use orq_agent_isolation_1::agent_isolation::claude_names::{ClaudeNamesFs, Doc, read_json_object};
use orq_boxes_remote_1::boxes::remote::fs::project_fs::{HostProjectFs, ProjectFsBoundedReadOptions, ProjectFsEntryKind, ProjectFsStatOptions};
use rt::path::{basename, dirname, join, resolve};
use rt::{Env, Result, fs, os, process, str16};
use serde_json::Value;
use std::rc::Rc;

/// Which settings files a launch loads (`launch.rs` `setting_sources`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeSettingsSources {
    Global,
    Profile,
    Isolated,
}

/// git's pointer files are a line long; anything past this is not one.
const MAX_POINTER_BYTES: i64 = 64 * 1024;

/// [`claude_settings_envs`]'s argument.
#[derive(Clone)]
pub struct ClaudeSettingsEnvsInput {
    /// The env the child's is built from: its `CLAUDE_CONFIG_DIR` (and `HOME`) locate the user file.
    pub env: Env,
    pub cwd: String,
    pub sources: ClaudeSettingsSources,
    /// The CLI's target OS (a box's, when remote), as `process.platform` names it; this machine's when absent. `win32` keeps its local file in
    /// the cwd.
    pub platform: Option<String>,
    /// boxes: where the project's files are read: a box chat's project lives in its box (the host directory is an empty stub). The user file
    /// is the host account home's, the source of truth the box's copy is synced from.
    pub project_fs: Option<Rc<dyn ClaudeNamesFs>>,
    /// The CLI's `HOME` (its env's; this process's home when unset): a repository rooted there keeps its local file in the cwd. This machine
    /// only.
    pub home: Option<String>,
}

impl ClaudeSettingsEnvsInput {
    /// The required fields; every other one absent.
    pub fn new(env: Env, cwd: impl Into<String>, sources: ClaudeSettingsSources) -> Self {
        Self { env, cwd: cwd.into(), sources, platform: None, project_fs: None, home: None }
    }
}

/// Each loaded settings file's `env` object, highest precedence first; a file without one (missing, unreadable, not an object) is left out.
pub async fn claude_settings_envs(input: ClaudeSettingsEnvsInput) -> Vec<Doc> {
    let user = join(&[&claude_config_dir(&input.env), "settings.json"]);
    let host_fs: Rc<dyn ClaudeNamesFs> = Rc::new(HostProjectFs);
    let fs = input.project_fs.clone().unwrap_or_else(|| host_fs.clone());
    let mut files: Vec<(String, Rc<dyn ClaudeNamesFs>)> = Vec::new();
    if input.sources != ClaudeSettingsSources::Isolated {
        let cwd = resolve(&[&input.cwd]);
        let local_dir = if input.platform.as_deref().unwrap_or(process::platform()) == "win32" {
            cwd.clone()
        } else {
            let host = input.project_fs.is_none().then_some(LocalFileHost { home: input.home.as_deref() });
            claude_local_settings_dir(&cwd, &*fs, host).await
        };
        let local = |dir: &str| (join(&[dir, ".claude", "settings.local.json"]), fs.clone());
        files.push(local(&local_dir));
        if local_dir != cwd {
            files.push(local(&cwd));
        }
        files.push((join(&[&cwd, ".claude", "settings.json"]), fs.clone()));
    }
    // Global: the lowest source. A profile chat's (and an isolated one's) rides the flag tier: the highest.
    if input.sources == ClaudeSettingsSources::Global {
        files.push((user, host_fs));
    } else {
        files.insert(0, (user, host_fs));
    }
    let docs = futures::future::join_all(files.iter().map(|(path, fs)| read_json_object(path, Some(&**fs)))).await;
    let env_of = |doc: Option<Doc>| match doc?.swap_remove("env") {
        Some(Value::Object(env)) => Some(env),
        _ => None,
    };
    docs.into_iter().filter_map(env_of).collect()
}

/// The `NODE_OPTIONS` the CLI would take from its settings files: the highest string one.
pub fn claude_settings_node_options(envs: &[Doc]) -> Option<String> {
    envs.iter().find_map(|env| env.get("NODE_OPTIONS")?.as_str()).map(str::to_owned)
}

/// The `ENABLE_TOOL_SEARCH` the CLI would run with: the highest settings file that sets it, else the process env's. A settings value that is
/// not a string reads as unknown (`None`) without falling through: whatever the CLI makes of it, it is not one a launch should override.
pub fn claude_tool_search_setting(envs: &[Doc], process_env: &Env) -> Option<String> {
    match envs.iter().find_map(|env| env.get("ENABLE_TOOL_SEARCH")) {
        Some(value) => value.as_str().map(str::to_owned),
        None => process_env.get("ENABLE_TOOL_SEARCH").cloned(),
    }
}

/// The CLI runs on this machine: what its own checks of the local file's root need.
struct LocalFileHost<'a> {
    home: Option<&'a str>,
}

/// Where Claude Code reads `.claude/settings.local.json` for `cwd` (resolved).
async fn claude_local_settings_dir(cwd: &str, project: &dyn ClaudeNamesFs, host: Option<LocalFileHost<'_>>) -> String {
    let Some(checkout) = git_checkout_of(cwd, project).await else { return cwd.to_owned() };
    let root = canonical_git_root(&checkout, project).await;
    if root == cwd {
        return root;
    }
    let kept = match host {
        None => kind_of(&join(&[&root, ".git"]), project, false).await.is_some(),
        Some(host) => {
            let home = host.home.map_or_else(os::homedir, str::to_owned);
            let real_home = fs::realpath(&home).await.unwrap_or_else(|_| resolve(&[&home]));
            let real_root = fs::realpath(&root).await.unwrap_or_else(|_| root.clone());
            real_root != real_home && owned_by_this_user(&root).await
        }
    };
    if kept { root } else { cwd.to_owned() }
}

/// The nearest directory from `cwd` up holding a `.git` (a directory, or a worktree's file); `None` outside one.
async fn git_checkout_of(cwd: &str, project: &dyn ClaudeNamesFs) -> Option<String> {
    let mut dir = cwd.to_owned();
    loop {
        if matches!(kind_of(&join(&[&dir, ".git"]), project, true).await, Some(ProjectFsEntryKind::Dir | ProjectFsEntryKind::File)) {
            return Some(dir);
        }
        let parent = dirname(&dir);
        if parent == dir {
            return None;
        }
        dir = parent;
    }
}

/// A worktree's main checkout: its `.git` file names `<main>/.git/worktrees/<name>`, whose `commondir` leads back to `<main>/.git` and whose
/// `gitdir` points back at the worktree. Anything that does not line up keeps the checkout itself. A bare repository's worktree resolves to the
/// bare repository when it has no `.git` of its own (whose local file then never qualifies: no `.git`). A box's pointers are host paths here:
/// only a Windows box maps paths, and its local file is the cwd's.
async fn canonical_git_root(checkout: &str, project: &dyn ClaudeNamesFs) -> String {
    main_checkout_of(checkout, project).await.unwrap_or_else(|| checkout.to_owned())
}

/// `None`: nothing lines up, so the checkout stays itself.
async fn main_checkout_of(checkout: &str, project: &dyn ClaudeNamesFs) -> Option<String> {
    let pointer = read_pointer(&join(&[checkout, ".git"]), project).await?;
    let git_dir = resolve(&[checkout, str16::trim(pointer.strip_prefix("gitdir:")?)]);
    let common_dir = resolve(&[&git_dir, &read_pointer(&join(&[&git_dir, "commondir"]), project).await?]);
    if dirname(&git_dir) != join(&[&common_dir, "worktrees"]) {
        return None;
    }
    let back_pointer = read_pointer(&join(&[&git_dir, "gitdir"]), project).await?;
    if resolve(&[&git_dir, &back_pointer]) != join(&[checkout, ".git"]) {
        return None;
    }
    if basename(&common_dir) != ".git" {
        return if kind_of(&join(&[&common_dir, ".git"]), project, false).await.is_some() { None } else { Some(common_dir) };
    }
    Some(dirname(&common_dir))
}

/// A git pointer file's text, trimmed; `None` when it is missing, unreadable, or not a file.
async fn read_pointer(path: &str, project: &dyn ClaudeNamesFs) -> Option<String> {
    if kind_of(path, project, true).await != Some(ProjectFsEntryKind::File) {
        return None;
    }
    let bytes = project.read(path, ProjectFsBoundedReadOptions::new(MAX_POINTER_BYTES + 1)).await.ok()?;
    (bytes.len() as i64 <= MAX_POINTER_BYTES).then(|| str16::trim(&rt::buffer::to_utf8(&bytes)).to_owned())
}

async fn kind_of(path: &str, project: &dyn ClaudeNamesFs, follow_symlinks: bool) -> Option<ProjectFsEntryKind> {
    project.stat(path, ProjectFsStatOptions { follow_symlinks }).await.ok().flatten().map(|stat| stat.kind)
}

/// Claude Code's ownership check of a local file's root: the root, its `.git` and its `.claude` (when present) all belong to the CLI's user:
/// this process's, as a local CLI runs as it.
async fn owned_by_this_user(root: &str) -> bool {
    owned_by(root, process::geteuid()).await.unwrap_or(false)
}

async fn owned_by(root: &str, uid: i64) -> Result<bool> {
    let root_uid = fs::stat(root).await?.uid;
    let git_uid = fs::lstat(&join(&[root, ".git"])).await?.uid;
    let claude_uid = fs::lstat_opt(&join(&[root, ".claude"])).await?.map(|info| info.uid);
    Ok(root_uid == uid && git_uid == uid && claude_uid.is_none_or(|claude_uid| claude_uid == uid))
}

#[cfg(test)]
#[path = "settings_env_test.rs"]
mod settings_env_test;
