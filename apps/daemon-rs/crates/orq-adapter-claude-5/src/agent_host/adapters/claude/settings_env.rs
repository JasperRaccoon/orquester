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
use orq_agent_isolation_1::agent_isolation::claude_names::{ClaudeNamesFs, Doc};
use rt::Env;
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
    todo!()
}

/// The `NODE_OPTIONS` the CLI would take from its settings files: the highest string one.
pub fn claude_settings_node_options(envs: &[Doc]) -> Option<String> {
    todo!()
}

/// The `ENABLE_TOOL_SEARCH` the CLI would run with: the highest settings file that sets it, else the process env's. A settings value that is
/// not a string reads as unknown (`None`) without falling through: whatever the CLI makes of it, it is not one a launch should override.
pub fn claude_tool_search_setting(envs: &[Doc], process_env: &Env) -> Option<String> {
    todo!()
}
