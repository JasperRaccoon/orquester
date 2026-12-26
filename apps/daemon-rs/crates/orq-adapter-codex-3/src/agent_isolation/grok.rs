//! Port of apps/daemon/src/agent-isolation/grok.ts
//!
//! Agent isolation: Grok exclusion lists and the profile `config.toml` (spec §6.3).
//!
//! Verified with Grok 1.0.46:
//! - `[skills] ignore` skips a listed directory's REAL entries but follows SYMLINKED ones, so every entry of `~/.claude/skills`,
//!   `~/.agents/skills`, `~/.claude/commands` and `~/.agents/commands` is listed by absolute path, and each symlinked entry's
//!   resolved target too ([`grok_skill_ignore_list`]). `compat.claude.skills` also loads `~/.claude/commands/*.md` as user skills;
//!   the repo's `.claude/commands` load as in a Global chat.
//! - Grok enables Claude-installed plugins on its own; `compat.claude.hooks = false` does not stop their hooks and `["*"]` does not
//!   work: only exact names in `[plugins] disabled` do ([`grok_discovered_plugin_names`]). Note `grok inspect` lists a disabled
//!   plugin as enabled; confirm with the debug log, not inspect.
//! - Every `[compat.claude.*]` / `[compat.cursor.*]` cell is off except `compat.claude.skills`: with it off the REPO's
//!   `.claude/skills` is lost too (and `[skills] paths` cannot bring it back), so it stays on and the user path is ignored instead.
//!   The same cells are also forced off by env ([`GROK_PROFILE_ENV`]), never `GROK_CLAUDE_SKILLS_ENABLED`.
//! - Grok rewrites its `config.toml` itself: render it at every spawn.
use rt::{Env, Result};
use toml_patch::TomlTable;

/// Env for a profile Grok process: Claude and Cursor rules, agents, MCP servers and hooks off, Cursor skills off. Claude skills
/// compat stays on (see the module header).
pub const GROK_PROFILE_ENV: [(&str, &str); 9] = [
    ("GROK_CLAUDE_RULES_ENABLED", "false"),
    ("GROK_CLAUDE_AGENTS_ENABLED", "false"),
    ("GROK_CLAUDE_MCPS_ENABLED", "false"),
    ("GROK_CLAUDE_HOOKS_ENABLED", "false"),
    ("GROK_CURSOR_RULES_ENABLED", "false"),
    ("GROK_CURSOR_AGENTS_ENABLED", "false"),
    ("GROK_CURSOR_MCPS_ENABLED", "false"),
    ("GROK_CURSOR_HOOKS_ENABLED", "false"),
    ("GROK_CURSOR_SKILLS_ENABLED", "false"),
];

/// The variable naming the `auth.json` Grok reads (and refreshes in place, under `<dir>/auth.json.lock`) instead of
/// `<GROK_HOME>/auth.json`: a profile home holds no credential, the account's file is used where it is.
pub const GROK_AUTH_PATH_ENV: &str = "GROK_AUTH_PATH";

/// The user-level skill and command roots, as Grok's own `~` spelling.
pub const GROK_USER_SKILL_ROOTS: [&str; 4] = ["~/.claude/skills", "~/.agents/skills", "~/.agents/commands", "~/.claude/commands"];

/// Whose entries [`grok_skill_ignore_list`] lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokSkillIgnoreListOptions {
    pub home: String,
    pub grok_home: String,
    pub hide_bundled: bool,
}

/// The `[skills] ignore` list for a profile Grok: [`GROK_USER_SKILL_ROOTS`], then for each of `<home>/.claude/skills`,
/// `<home>/.agents/skills`, `<home>/.claude/commands` and `<home>/.agents/commands` every entry by absolute path and, for a
/// symlinked entry, its realpath as well (a dangling link contributes only its own path); a root that is itself a symlink adds its
/// realpath too. Plus `<grok_home>/bundled/skills` when `hide_bundled`. Missing directories are skipped; the result has no
/// duplicates. Compute it at every spawn: a skill linked in later must be listed.
pub async fn grok_skill_ignore_list(options: &GrokSkillIgnoreListOptions) -> Vec<String> {
    let _ = options;
    todo!()
}

/// `{ ok: true, names }` is `Ok(names)`, `{ ok: false, error }` is `Err(error)`.
pub type GrokPluginNamesResult = std::result::Result<Vec<String>, String>;

/// What [`grok_discovered_plugin_names`] runs.
#[derive(Clone, Debug, Default)]
pub struct GrokDiscoveredPluginNamesOptions {
    pub grok_bin: String,
    pub env: Env,
    pub cwd: String,
    /// 30 s by default.
    pub timeout_ms: Option<i64>,
    /// Arguments to `grok_bin`; `["inspect", "--json"]` unless a test runs a fake.
    pub args: Option<Vec<String>>,
}

/// Runs `grok inspect --json` (with `env`, `GROK_HOME` set to the profile home, and `cwd`) and answers the exact `.plugins[].name`
/// values, in report order, without duplicates. A spawn failure, a non-zero exit, a deadline or an unreadable report is an error
/// text.
pub async fn grok_discovered_plugin_names(options: GrokDiscoveredPluginNamesOptions) -> GrokPluginNamesResult {
    let _ = options;
    todo!()
}

/// `.plugins[].name` of an inspect report (exact strings; non-string names skipped).
pub fn parse_plugin_names(stdout: &str) -> GrokPluginNamesResult {
    let _ = stdout;
    todo!()
}

/// What the profile `config.toml` is made of. TOML tables, not JSON: a carried-over date or big integer is written back as one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GrokProfileConfigInput {
    /// The global `config.toml`, parsed; filtered with `grok_runtime_config` here again.
    pub carried_over: TomlTable,
    /// `[mcp_servers.<name>]` tables, in Grok's own shape.
    pub mcp_servers: TomlTable,
    /// From [`grok_skill_ignore_list`].
    pub skills_ignore: Vec<String>,
    /// Exact names of every discovered plugin that is not the profile's.
    pub plugins_disabled: Vec<String>,
}

/// The profile config as TOML text (sub-tables as `[a.b]` sections, deeper ones inline): the carried-over runtime settings, then
/// `[cli] auto_update = false, use_leader = false` (other `cli` keys kept), the compat cells, `[skills] ignore`, `[plugins]
/// disabled` and `[mcp_servers]`. The recipe's keys win.
pub fn render_grok_profile_config_toml(input: &GrokProfileConfigInput) -> Result<String> {
    let _ = input;
    todo!()
}
