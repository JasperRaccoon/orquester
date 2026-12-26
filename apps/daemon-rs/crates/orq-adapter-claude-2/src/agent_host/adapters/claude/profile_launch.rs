//! Port of apps/daemon/src/agent-host/adapters/claude/profile-launch.ts
//!
//! Claude adapter: what a profile thread launches with (Agent Profiles spec §6.0, §6.1).
//!
//! Claude keeps the account's `CLAUDE_CONFIG_DIR`; a profile chat differs from a Global one only in its SDK options (`launch.rs`).
//! [`load_claude_profile_launch`] gathers their inputs at every session start:
//! - the prepared section (`load_profile_manifest::<ClaudePreparedSection>`; a missing or mismatched one FAILS the start, never a Global
//!   launch) and the files it names: the generated and copied plugins, the instructions, the MCP servers (with secrets);
//! - the account's user `settings.json` (`<CLAUDE_CONFIG_DIR>/settings.json`), filtered by `claude_runtime_settings`: the runtime settings a
//!   profile chat carries over (§6.0). Missing or invalid reads as `{}`;
//! - what keeps the PROJECT's own files loading as in a Global chat although the recipe would drop them: its `.claude/` skills and commands
//!   are added to the `skills` allow-list, and its `.mcp.json` servers (minus `disabledMcpjsonServers`) are passed explicitly, since
//!   `strictMcpConfig` ignores them;
//! - every plugin id the account has installed or the project's settings enable, to switch off at the flag tier: probed on 2.1.285, a
//!   project's `.claude/settings.json` `enabledPlugins` DOES turn on a globally installed plugin under `settingSources: ["project",
//!   "local"]`, and `enabledPlugins: {id: false}` in `--settings` turns it off again. The profile's own plugins load by path
//!   (`<name>@inline`), so the override never touches them.
//!
//! The project's files (`.claude/settings*.json`, `.mcp.json` up the tree, `.claude/` skills and commands) are read where they live: a box
//! project's in its box (`where_.project_fs`, the host directory being an empty stub); the account's and the profile's files are always this
//! machine's.
//!
//! Secrets: the MCP servers and the carried settings (`env`, auth helpers) never reach argv. The launch writes them to 0600 files in a 0700
//! per-thread directory ([`write_claude_profile_launch_files`]) and passes the paths; the session removes the directory when it ends. The
//! host's tmp dir may be a shared `TMPDIR`, so the `claude-profile-launch` parent and the per-thread dir must each be a real directory (not a
//! symlink) owned by this user with no group/other bits, created that way, else the start is refused rather than writing secrets where
//! someone else can read or swap them.
use claude_sdk::SdkPluginConfig;
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_agent_isolation_1::agent_isolation::claude_names::{ClaudeNamesFs, Doc};
use orq_session_profiles_1::session_profiles::manifest::claude::ClaudePreparedHooks;
use rt::Result;
use std::fmt;
use std::rc::Rc;

/// Env a profile chat adds (spec §6.1): no claude.ai connectors, no auto-memory.
pub const CLAUDE_PROFILE_ENV: [(&str, &str); 2] = [("ENABLE_CLAUDEAI_MCP_SERVERS", "false"), ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")];

/// Everything `build_claude_query_options` needs for a profile chat. Holds SECRETS (`mcp_servers`, `carried_settings`), which its `Debug`
/// leaves out.
#[derive(Clone, Default, PartialEq)]
pub struct ClaudeProfileLaunch {
    /// The generated plugin, then each copied plugin (MCP lifted by the preparer, so `skip_mcp_discovery`). Absolute.
    pub plugins: Vec<SdkPluginConfig>,
    /// The SDK `skills` allow-list (prepared list + the project's own names); absent = omit the option.
    pub skills: Option<Vec<String>>,
    /// The profile's instructions; `""` when it has none.
    pub instructions: String,
    pub hooks: ClaudePreparedHooks,
    pub disable_workflows: bool,
    /// No built-in tool at all (`tools: []`): a managed profile whose chats work only through MCP tools.
    pub disable_builtin_tools: Option<bool>,
    /// The account's user settings minus the item keys (`claude_runtime_settings`).
    pub carried_settings: Doc,
    /// Installed or project-enabled plugin ids to switch off at the flag tier.
    pub disabled_plugin_ids: Vec<String>,
    /// The project's `.mcp.json` servers (not disabled), then the profile's: the profile wins a name.
    pub mcp_servers: IndexMap<String, Doc>,
}

impl fmt::Debug for ClaudeProfileLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeProfileLaunch")
            .field("plugins", &self.plugins)
            .field("skills", &self.skills)
            .field("disabled_plugin_ids", &self.disabled_plugin_ids)
            .field("mcp_server_names", &self.mcp_servers.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Where a profile chat's launch files go, and what they are called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeProfileLaunchFiles {
    pub dir: String,
    pub settings: String,
    pub mcp_config: String,
}

/// `<tmpDir>/claude-profile-launch/<threadId>/{settings.json,mcp.json}`.
pub fn claude_profile_launch_files(tmp_dir: &str, thread_id: &str) -> ClaudeProfileLaunchFiles {
    todo!()
}

/// [`load_claude_profile_launch`]'s last argument.
#[derive(Clone)]
pub struct ClaudeProfileLaunchWhere {
    /// The account's `CLAUDE_CONFIG_DIR` (`claude_config_dir(env)`).
    pub config_dir: String,
    /// `.claude.json` of that account (`<CLAUDE_CONFIG_DIR>/.claude.json`, else `~/.claude.json`).
    pub claude_json: String,
    /// The child's `HOME`: where the project walk for `.claude/` skills stops.
    pub home: String,
    /// boxes: where the project's files are read: the box's (`BoxProjectFs`, host paths mapped) for a box thread; this machine's when
    /// absent. `home` is then the box's.
    pub project_fs: Option<Rc<dyn ClaudeNamesFs>>,
}

/// The thread's profile launch, or `None` for a Global thread (no `profile`). Fails with a `ProfileLaunchError` (the start fails with its
/// message) when the prepared directory cannot be launched from. `profile` and `cwd` are `StartSessionInput`'s.
pub async fn load_claude_profile_launch(
    profile: Option<&HostThreadProfile>,
    cwd: &str,
    where_: &ClaudeProfileLaunchWhere,
) -> Result<Option<ClaudeProfileLaunch>> {
    todo!()
}

/// What goes in a profile chat's launch files. SECRETS: no `Debug`.
#[derive(Clone, Default, PartialEq)]
pub struct ClaudeProfileLaunchContents {
    /// The flag-tier settings.
    pub settings: Doc,
    /// `{ mcpServers }`, when there are servers.
    pub mcp_config: Option<Doc>,
}

/// Writes the launch's files (`BuiltClaudeQueryOptions::profile_files`) into a private 0700 per-thread dir. A `mcp_config` that is not there
/// removes an earlier one's file.
pub async fn write_claude_profile_launch_files(files: &ClaudeProfileLaunchFiles, contents: &ClaudeProfileLaunchContents) -> Result<()> {
    todo!()
}

/// Removes the launch's files; never fails. Nothing is removed through a parent that is not a real directory.
pub async fn remove_claude_profile_launch_files(files: &ClaudeProfileLaunchFiles) {
    todo!()
}
