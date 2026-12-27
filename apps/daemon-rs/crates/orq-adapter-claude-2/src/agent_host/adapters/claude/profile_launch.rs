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
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_isolation::runtime_settings::claude_runtime_settings;
use orq_adapters_1::agent_host::adapters::profile_manifest::{ProfileLaunchError, load_profile_manifest};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_agent_isolation_1::agent_isolation::claude_names::{
    ClaudeNamesFs, Doc, claude_installed_plugin_ids, claude_project_entry_names, claude_project_mcp_servers, mcp_servers_of,
    read_json_object,
};
use orq_session_profiles_1::session_profiles::manifest::claude::{ClaudePreparedHooks, ClaudePreparedSection};
use rt::fs::{MkdirOptions, RmOptions};
use rt::json::{self, Value};
use rt::path::{SEP, dirname, join, resolve};
use rt::{Result, crypto, fs, process, str16};
use serde::Serialize;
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
    let dir = join(&[tmp_dir, "claude-profile-launch", thread_id]);
    ClaudeProfileLaunchFiles { settings: join(&[&dir, "settings.json"]), mcp_config: join(&[&dir, "mcp.json"]), dir }
}

const NOT_LOADED: &str = "This chat's Agent Profile could not be loaded, so the agent was not started:";

/// A manifest path resolved inside the prepared dir; fails for one that escapes it.
fn inside(prepared_dir: &str, relative: &str) -> Result<String> {
    let root = resolve(&[prepared_dir]);
    let path = resolve(&[&root, relative]);
    if !path.starts_with(&format!("{root}{SEP}")) {
        let message = format!("{NOT_LOADED} the prepared path \"{relative}\" is outside its directory.");
        return Err(ProfileLaunchError::new(message).into());
    }
    Ok(path)
}

async fn read_prepared(path: &str, what: &str) -> Result<String> {
    let missing = |_| ProfileLaunchError::new(format!("{NOT_LOADED} its {what} is missing from the prepared directory.")).into();
    fs::read_file_to_string(path).await.map_err(missing)
}

fn string_list(doc: Option<&Doc>, key: &str) -> Vec<String> {
    let list = doc.and_then(|doc| doc.get(key)?.as_array());
    list.into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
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
    let section = load_profile_manifest::<ClaudePreparedSection>(profile).await?;
    let (Some(section), Some(profile)) = (section, profile) else {
        return Ok(None);
    };
    let prepared_dir = &profile.prepared_dir;

    let mut plugins = Vec::new();
    if let Some(plugin) = &section.local_plugin {
        plugins.push(SdkPluginConfig::local(inside(prepared_dir, &plugin.path)?));
    }
    for plugin in &section.plugins {
        plugins.push(SdkPluginConfig { skip_mcp_discovery: Some(true), ..SdkPluginConfig::local(inside(prepared_dir, &plugin.path)?) });
    }

    let instructions = match &section.instructions_file {
        Some(file) => str16::trim(&read_prepared(&inside(prepared_dir, file)?, "instructions file").await?).to_owned(),
        None => String::new(),
    };

    let mut profile_servers = IndexMap::new();
    if let Some(file) = &section.mcp_config {
        let text = read_prepared(&inside(prepared_dir, file)?, "MCP server file").await?;
        let unreadable = |_| ProfileLaunchError::new(format!("{NOT_LOADED} its MCP server file does not read."));
        profile_servers = mcp_servers_of(json::parse(&text).map_err(unreadable)?.as_object());
    }

    let user_settings = read_json_object(&join(&[&where_.config_dir, "settings.json"]), None).await.unwrap_or_default();
    let carried_settings = claude_runtime_settings(&user_settings);

    let project_fs = where_.project_fs.as_deref();
    let project_settings = rt::promise::all_settled(["settings.json", "settings.local.json"].map(|name| {
        let (file, project_fs) = (join(&[cwd, ".claude", name]), where_.project_fs.clone());
        async move { read_json_object(&file, project_fs.as_deref()).await }
    }))
    .await;
    let claude_json = read_json_object(&where_.claude_json, None).await;
    let project_entry = claude_json.as_ref().and_then(|doc| doc.get("projects")?.as_object()?.get(&resolve(&[cwd]))?.as_object());

    let mut disabled_mcp: IndexSet<String> = string_list(Some(&carried_settings), "disabledMcpjsonServers").into_iter().collect();
    disabled_mcp.extend(project_settings.iter().flat_map(|doc| string_list(doc.as_ref(), "disabledMcpjsonServers")));
    disabled_mcp.extend(string_list(project_entry, "disabledMcpjsonServers"));
    // A managed profile without built-in tools (the Knowledge indexer) gets its own servers only: the `.mcp.json` walk goes up to `/`, so a
    // chat in the appdir would otherwise lift whatever `~/.mcp.json` (or a repo root's, for a `.stage` appdir) declares into an unattended chat.
    let no_builtin_tools = section.disable_builtin_tools == Some(true);
    let mut mcp_servers = if no_builtin_tools { IndexMap::new() } else { claude_project_mcp_servers(cwd, project_fs).await };
    mcp_servers.retain(|name, _| !disabled_mcp.contains(name));
    mcp_servers.extend(profile_servers);

    let mut disabled_plugin_ids: IndexSet<String> = claude_installed_plugin_ids(&where_.config_dir).await.into_iter().collect();
    for enabled in project_settings.iter().filter_map(|doc| doc.as_ref()?.get("enabledPlugins")?.as_object()) {
        disabled_plugin_ids.extend(json::keys(enabled).into_iter().map(str::to_owned));
    }

    let skills = match section.skills {
        Some(skills) => {
            let mut names: IndexSet<String> = skills.into_iter().collect();
            names.extend(claude_project_entry_names(cwd, &where_.home, project_fs).await);
            Some(names.into_iter().collect())
        }
        None => None,
    };

    Ok(Some(ClaudeProfileLaunch {
        plugins,
        skills,
        instructions,
        hooks: section.hooks,
        disable_workflows: section.disable_workflows,
        disable_builtin_tools: no_builtin_tools.then_some(true),
        carried_settings,
        disabled_plugin_ids: disabled_plugin_ids.into_iter().collect(),
        mcp_servers,
    }))
}

/// What goes in a profile chat's launch files. SECRETS: no `Debug`.
#[derive(Clone, Default, PartialEq)]
pub struct ClaudeProfileLaunchContents {
    /// The flag-tier settings.
    pub settings: Doc,
    /// `{ mcpServers }`, when there are servers.
    pub mcp_config: Option<Doc>,
}

/// Writes `value` as JSON to `path` (0600) via a temp file and a rename.
async fn write_secret_json(path: &str, value: &impl Serialize) -> Result<()> {
    let tmp = format!("{path}.{}.tmp", crypto::random_uuid());
    let handle = fs::open_with_mode(&tmp, "wx", 0o600).await?;
    let written = handle.write_file(format!("{}\n", json::stringify_pretty(value, 2))).await;
    handle.close().await?;
    written?;
    fs::chmod(&tmp, 0o600).await?;
    fs::rename(&tmp, path).await
}

/// `path` as a private directory: created 0700 when missing, else it must already be a real directory (not a symlink) owned by this process's
/// user with no group/other permission bits. Fails with a `ProfileLaunchError` otherwise.
async fn private_dir(path: &str) -> Result<()> {
    if let Err(error) = fs::mkdir(path, MkdirOptions::new().mode(0o700)).await
        && error.code() != Some("EEXIST")
    {
        return Err(error);
    }
    let info = fs::lstat(path).await?;
    let uid = process::getuid();
    let problem = if info.is_symbolic_link() {
        "is a symlink".to_owned()
    } else if !info.is_directory() {
        "is not a directory".to_owned()
    } else if info.uid != uid {
        format!("belongs to uid {}, not {uid}", info.uid)
    } else if info.mode & 0o077 != 0 {
        format!("has mode {:04o}, not 0700", info.mode & 0o777)
    } else {
        return Ok(());
    };
    let message = format!("This chat's Agent Profile launch files were not written, so the agent was not started: {path} {problem}.");
    Err(ProfileLaunchError::new(message).into())
}
/// Writes the launch's files (`BuiltClaudeQueryOptions::profile_files`) into a private 0700 per-thread dir. A `mcp_config` that is not there
/// removes an earlier one's file.
pub async fn write_claude_profile_launch_files(files: &ClaudeProfileLaunchFiles, contents: &ClaudeProfileLaunchContents) -> Result<()> {
    let parent = dirname(&files.dir);
    fs::mkdir(&dirname(&parent), MkdirOptions::RECURSIVE).await?;
    private_dir(&parent).await?;
    private_dir(&files.dir).await?;
    write_secret_json(&files.settings, &contents.settings).await?;
    match &contents.mcp_config {
        Some(mcp_config) => write_secret_json(&files.mcp_config, mcp_config).await,
        None => fs::rm(&files.mcp_config, RmOptions::FORCE).await,
    }
}

/// Removes the launch's files; never fails. Nothing is removed through a parent that is not a real directory.
pub async fn remove_claude_profile_launch_files(files: &ClaudeProfileLaunchFiles) {
    if fs::lstat(&dirname(&files.dir)).await.is_ok_and(|parent| parent.is_directory()) {
        let _ = fs::rm(&files.dir, RmOptions::RECURSIVE_FORCE).await;
    }
}
