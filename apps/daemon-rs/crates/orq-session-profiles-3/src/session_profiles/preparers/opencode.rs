//! Port of apps/daemon/src/session-profiles/preparers/opencode.ts
//!
//! Agent Profiles, OpenCode's preparer and launch contribution (spec §6.0, §6.4). OpenCode has no managed accounts and `opencode serve` reads
//! its config once, at start, so a profile chat runs on its own keyed server of the project (`agent_host/adapters/opencode/server.rs`) whose env
//! points at this prepared (version) directory:
//!
//! ```text
//! opencode/                 OPENCODE_CONFIG_DIR (manifest/opencode.rs has the section)
//!   opencode.json           §6.0: the Global config.json + opencode.json + opencode.jsonc merged as OpenCode merges them, minus the item keys
//!                           (opencode_runtime_config), plus the profile's mcp, skills.paths = the REPO's .claude/skills and .agents/skills
//!                           (the two disable flags drop them with the user ones) and, when built-ins are hidden, permission.skill denying
//!                           customize-opencode. SECRETS: 0600.
//!   AGENTS.md               the profile's instructions, ALWAYS written (empty without any): OpenCode takes the first existing of
//!                           <config dir>/AGENTS.md and ~/.claude/CLAUDE.md as THE global instruction file and skips an empty one, so the
//!                           user's CLAUDE.md never loads; the launch refuses a version without it
//!   skills/<name>/          the profile's skills
//!   commands/<name>.md      the profile's commands (git/pr → commands/git/pr.md)
//!   plugin/                 every top-level *.js/*.ts/*.mjs of each profile plugin's cache, plus Orquester's orquester-status.js (its only
//!                           copy this server loads: the real ~/.config/opencode is never read)
//! xdg/                      XDG_CONFIG_HOME: a symlink to every entry of the real ~/.config EXCEPT opencode (build_xdg_config_shadow), so gh,
//!                           git and the like keep their config while the global OpenCode dir is never read
//! home/                     OPENCODE_TEST_HOME: empty. OpenCode reads <home>/.opencode as a config dir whatever the two dirs above say; <home>
//!                           is this variable or else the real HOME (agent_isolation/opencode_home.rs)
//! ```
//!
//! `$HOME/.opencode`. The variable is undocumented, so preparation probes the CLI binary (`probe_opencode_test_home`, once per binary) and
//! records `testHome.verified`. Unproven, a user `~/.opencode` holding config refuses preparation AND every launch (it may appear later).
//!
//! WRITABLE CONFIG DIR. OpenCode writes `.gitignore`, `package.json`, `bun.lock` and `node_modules/` into every config dir it loads, here
//! `opencode/` and the shadow's own `xdg/opencode/`. Both are real, Orquester-owned directories inside the version dir: the PATH CONTRACT lets
//! the CLI running in a version write there, the lifecycle never hashes a version's content, and they go with the version when the GC collects
//! it. Nothing of the profile is ever written into them by OpenCode.
//!
//! SHADOW TIMING. The shadow is built at preparation (so a version is complete on its own: the host may launch the persisted `launch.json` when
//! the daemon cannot be asked) AND refreshed by [`opencode_launch_contribution`] at every launch, because the real `~/.config` gains and loses
//! entries without any profile change. The refresh only adds, retargets or removes the shadow's own symlinks (atomic per link), the one
//! launch-time write into a published version; it never touches `opencode/`, a real entry a tool created in the shadow, or the real `~/.config`.
//!
//! LAUNCH. `serverPool { key: "profile:<profileId>:<version dir>", env: {XDG_CONFIG_HOME, OPENCODE_CONFIG_DIR, OPENCODE_DISABLE_EXTERNAL_SKILLS=1,
//! OPENCODE_DISABLE_CLAUDE_CODE_SKILLS=1, OPENCODE_TEST_HOME}, unsetEnv: [OPENCODE_CONFIG] }`: a new version is a new key, so an edited profile
//! starts a new server at the thread's next start and the old one closes once idle. `XDG_DATA_HOME` (auth and the session DB, shared with
//! Global) and Orquester's `OPENCODE_CONFIG_CONTENT` (loaded LAST by OpenCode, so it still wins) are left as they are; nothing goes into the
//! thread's own `launchEnv`, which OpenCode's shared servers do not read.
//!
//! Project instructions load as in Global (verified on 1.18.34): the repo's `AGENTS.md`, else its `CLAUDE.md`. OpenCode 1.18.34 reads no project
//! `.mcp.json` in Global or here.
use super::{DIR_MODE, write_new};
use crate::session_profiles::launch::{ProfileLaunchContext, ProfileLaunchContribution};
use crate::session_profiles::manifest::PreparedSections;
use crate::session_profiles::preparer::{SessionProfilePrepareContext, SessionProfilePrepareInputsContext, SessionProfilePreparer};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_adapter_codex_3::agent_isolation::{
    BuildXdgConfigShadowOptions, OPENCODE_TEST_HOME_ENV, OpencodeTestHomeProbe, ProbeOpencodeTestHomeOptions, build_xdg_config_shadow,
    opencode_home_config_items, opencode_runtime_config, probe_opencode_test_home,
};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadServerPool;
use orq_agent_profile_adapters_1::agent_profile::adapters::opencode::config::{CONFIG_FILE_NAMES, merge_config_values, read_config_state};
use orq_agent_profile_adapters_1::agent_profile::adapters::opencode::mcp::mcp_entry_from_portable;
use orq_agent_profile_adapters_1::agent_profile::adapters::opencode::validate::check_command_frontmatter;
use orq_agent_profile_infra_1::agent_profile::adapters::types::PortableMcpServer;
use orq_agent_profile_infra_1::agent_profile::infra::frontmatter::{FrontmatterYamlOptions, parse_markdown_document};
use orq_agent_profile_infra_1::agent_profile::infra::tree::{CopyEntryOptions, SymlinkPolicy, copy_entry};
use orq_api_5::api_pkg::{McpTransport, SessionProfileAgentId};
use orq_api_agent_chat_13::api_pkg::agent_chat::{OPENCODE_SESSION_TOOLS_SERVER_PATTERN, SESSION_TOOLS_SERVER_NAME};
use orq_root_1::agent_hooks::{OPENCODE_STATUS_PLUGIN_FILE, open_code_status_plugin_source};
use orq_root_3::session_profiles::resolve::ResolvedMcpServer;
use orq_session_profiles_1::session_profiles::manifest::opencode::{OpenCodePreparedPlugin, OpenCodePreparedSection, OpenCodePreparedTestHome};
use rt::fs::{self, MkdirOptions};
use rt::json::{self, Map, Value};
use rt::path::{dirname, extname, is_absolute, join, resolve};
use rt::{Error, Promise, str16};
use serde_json::json;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// The pool key of a prepared version (lives with the manifest section: the agent host reads it too).
pub use orq_session_profiles_1::session_profiles::manifest::opencode::opencode_profile_pool_key;

/// Bump the leading number when the prepared output changes for the same inputs. The suffix follows the status plugin's source, so a new plugin
/// re-prepares every OpenCode profile.
static OPENCODE_PREPARER_VERSION: LazyLock<String> =
    LazyLock::new(|| format!("3.{}", rt::str16::slice(&rt::crypto::sha256_hex(open_code_status_plugin_source()), 0, 8)));

/// OpenCode's one built-in skill (1.18.34); denied when the profile hides built-ins.
const OPENCODE_BUILTIN_SKILLS: [&str; 1] = ["customize-opencode"];

/// The repo's own skill folders, brought back by `skills.paths` (relative to the session's directory).
const OPENCODE_PROJECT_SKILL_PATHS: [&str; 2] = [".claude/skills", ".agents/skills"];

/// The variables a profile server starts with (besides the dirs): the user's `~/.claude/skills` and `~/.agents/skills` off. Not
/// `OPENCODE_DISABLE_CLAUDE_CODE`: it also drops a repo's own `CLAUDE.md`; the `~/.claude/CLAUDE.md` fallback is stopped by the always-present
/// `AGENTS.md`.
const OPENCODE_PROFILE_FLAGS: [&str; 2] = ["OPENCODE_DISABLE_EXTERNAL_SKILLS", "OPENCODE_DISABLE_CLAUDE_CODE_SKILLS"];

/// Removed from a profile server's env: an extra config FILE the launcher env may name (user items).
const OPENCODE_PROFILE_UNSET: [&str; 1] = ["OPENCODE_CONFIG"];

const CONFIG_DIR: &str = "opencode";
const XDG_DIR: &str = "xdg";
const TEST_HOME_DIR: &str = "home";
/// The probe's scratch, inside the staging dir and removed before it is published.
const PROBE_DIR: &str = ".probe-test-home";
const CONFIG_FILE: &str = "opencode.json";
const INSTRUCTIONS_FILE: &str = "AGENTS.md";
const PLUGIN_EXTENSIONS: [&str; 3] = [".js", ".ts", ".mjs"];
const SCHEMA_URL: &str = "https://opencode.ai/config.json";

/// `{file:./x}` resolves against the config file's dir: make it absolute before the config moves.
fn absolutize_file_refs(value: Value, base_dir: &str) -> Value {
    match value {
        Value::String(text) => rt::re!(r"\{file:([^}]+)\}", "g")
            .replace_with(&text, |m| match m.str(1) {
                path if path.starts_with("~/") || is_absolute(path) => m.text().to_owned(),
                path => format!("{{file:{}}}", resolve(&[base_dir, path])),
            })
            .into(),
        Value::Array(entries) => entries.into_iter().map(|entry| absolutize_file_refs(entry, base_dir)).collect(),
        Value::Object(entries) => absolutize_entries(entries, base_dir).into(),
        value => value,
    }
}

fn absolutize_entries(entries: Map<String, Value>, base_dir: &str) -> Map<String, Value> {
    entries.into_iter().map(|(key, entry)| (key, absolutize_file_refs(entry, base_dir))).collect()
}

/// The Global config as OpenCode merges it; fails when a file does not parse (what loads is unknowable).
async fn global_config(dir: &str) -> rt::Result<Map<String, Value>> {
    let mut values = Vec::new();
    for file in read_config_state(dir).await.files {
        let Some(value) = file.value else {
            let reason = file.error.as_deref().unwrap_or("it does not parse");
            return Err(Error::new(format!("The Global OpenCode config {} could not be read: {reason}.", file.path)));
        };
        values.push(absolutize_entries(value, &dirname(&file.path)));
    }
    Ok(merge_config_values(&values))
}

/// `permission` (`None`: undefined) with `skill` rules denying `hidden` added LAST (OpenCode's last matching rule wins).
pub fn with_skills_denied(permission: Option<&Value>, hidden: &[impl AsRef<str>]) -> Map<String, Value> {
    let rules = |value: Option<Value>| match value {
        Some(Value::String(action)) => Map::from_iter([("*".to_owned(), action.into())]),
        Some(Value::Object(rules)) => rules,
        _ => Map::new(),
    };
    let mut permission = rules(permission.cloned());
    let mut skill = rules(json::delete(&mut permission, "skill"));
    for name in hidden {
        json::delete(&mut skill, name.as_ref());
        skill.insert(name.as_ref().to_owned(), "deny".into());
    }
    permission.insert("skill".to_owned(), skill.into());
    permission
}

/// A profile MCP server as OpenCode's `mcp.<name>` entry (known keys only; refused shapes fail).
fn opencode_mcp_entry(server: &ResolvedMcpServer) -> rt::Result<Map<String, Value>> {
    let stdio = server.transport == McpTransport::Stdio;
    let timeout = server.advanced.get("timeout").filter(|timeout| timeout.is_number());
    let portable = PortableMcpServer {
        name: server.name.clone(),
        transport: server.transport,
        command: server.command.clone(),
        args: server.args.clone(),
        cwd: server.cwd.clone().filter(|cwd| !cwd.is_empty()),
        url: server.url.clone(),
        env: Some(server.env.clone()).filter(|env| stdio && !env.is_empty()),
        headers: Some(server.headers.clone()).filter(|headers| !stdio && !headers.is_empty()),
        advanced: timeout.map(|timeout| Map::from_iter([("timeout".to_owned(), timeout.clone())])),
    };
    // The message names the field, never a value.
    mcp_entry_from_portable(&portable)
        .map_err(|error| Error::new(format!("The MCP server \"{}\" cannot run in OpenCode: {}", server.name, error.message())))
}

/// The top-level plugin files of a profile plugin's cache dir (real files only).
async fn plugin_files(cache_dir: &str) -> rt::Result<Vec<String>> {
    let mut names = fs::readdir(cache_dir).await?;
    rt::sort::sort(&mut names);
    let mut out = Vec::new();
    for name in names {
        if PLUGIN_EXTENSIONS.contains(&extname(&name).as_str()) && fs::lstat(&join(&[cache_dir, &name])).await?.is_file() {
            out.push(name);
        }
    }
    Ok(out)
}

/// The refusal when `<home>/.opencode` holds config a profile server would load: OpenCode reads it whatever XDG_CONFIG_HOME /
/// OPENCODE_CONFIG_DIR say, and the override is not proven.
pub fn opencode_home_leak_message(home: &str, items: &[impl AsRef<str>], reason: &str) -> String {
    let items: Vec<&str> = items.iter().map(AsRef::as_ref).collect();
    format!(
        "~/.opencode would leak into profile chats: {} holds {}, which OpenCode loads in every chat, and {OPENCODE_TEST_HOME_ENV} cannot be \
         relied on to keep it out ({reason}). Move those into ~/.config/opencode or remove them, then try again.",
        join(&[home, ".opencode"]),
        items.join(", ")
    )
}

thread_local! {
    /// Probes that proved the override (or are running), per CLI binary (path, size, mtime): one probe per installed OpenCode.
    static PROVEN_TEST_HOME: RefCell<HashMap<String, Promise<OpencodeTestHomeProbe>>> = RefCell::default();
    /// One shadow refresh per shadow dir at a time: two launches of one version share it.
    static SHADOW_REFRESHES: RefCell<HashMap<String, Promise<rt::Result<()>>>> = RefCell::default();
}

async fn verify_test_home(cli_bin: Option<&str>, scratch_dir: String) -> OpencodeTestHomeProbe {
    let ineffective = |reason: String| OpencodeTestHomeProbe::Ineffective { reason };
    let Some(cli_bin) = json::non_empty(cli_bin) else { return ineffective("no OpenCode binary was found to check it".to_owned()) };
    let Ok(info) = fs::stat(cli_bin).await else { return ineffective(format!("the OpenCode binary {cli_bin} could not be read")) };
    let key = format!("{cli_bin}\0{}\0{}", info.size, info.mtime_ms());
    if let Some(known) = PROVEN_TEST_HOME.with_borrow(|proven| proven.get(&key).cloned()) {
        return known.await;
    }
    let options = ProbeOpencodeTestHomeOptions { opencode_bin: cli_bin.to_owned(), scratch_dir, ..Default::default() };
    let probe = rt::spawn(probe_opencode_test_home(options));
    PROVEN_TEST_HOME.with_borrow_mut(|proven| proven.insert(key.clone(), probe.clone()));
    let result = probe.await;
    if !result.effective() {
        PROVEN_TEST_HOME.with_borrow_mut(|proven| proven.remove(&key));
    }
    result
}

async fn prepare_opencode(ctx: &SessionProfilePrepareContext) -> rt::Result<OpenCodePreparedSection> {
    let resolved = &ctx.resolved;
    let staging = &ctx.staging_dir;
    let profile_id = &resolved.profile_id;
    let config_dir = join(&[staging, CONFIG_DIR]);
    fs::mkdir(&config_dir, MkdirOptions::new().mode(DIR_MODE)).await?;

    // MCP servers: Orquester's own names are its session tools' (registered per thread by the host).
    let mut mcp = Map::new();
    for server in &resolved.mcp_servers {
        let name = &server.name;
        if name == SESSION_TOOLS_SERVER_NAME || OPENCODE_SESSION_TOOLS_SERVER_PATTERN.test(name) {
            ctx.logger.warn(&format!("OpenCode profile {profile_id}: the MCP server name \"{name}\" is Orquester's own; it was left out."));
            continue;
        }
        mcp.insert(name.clone(), opencode_mcp_entry(server)?.into());
    }
    let mcp_server_names = json::keys(&mcp).into_iter().map(str::to_owned).collect();

    let hidden_skills: &[&str] = if resolved.settings.hide_builtin_skills { &OPENCODE_BUILTIN_SKILLS } else { &[] };
    let runtime = opencode_runtime_config(&global_config(&ctx.system_homes.opencode_dir).await?);
    let permission = (!hidden_skills.is_empty()).then(|| with_skills_denied(runtime.get("permission"), hidden_skills));
    let mut config = Map::from_iter([("$schema".to_owned(), SCHEMA_URL.into())]);
    config.extend(runtime);
    if !mcp.is_empty() {
        config.insert("mcp".to_owned(), mcp.into());
    }
    config.insert("skills".to_owned(), json!({ "paths": OPENCODE_PROJECT_SKILL_PATHS }));
    if let Some(permission) = permission {
        config.insert("permission".to_owned(), permission.into());
    }
    write_new(&join(&[&config_dir, CONFIG_FILE]), &format!("{}\n", json::stringify_pretty(&config, 2)), 0o600).await?;

    // ALWAYS written, empty without instructions: OpenCode takes the first of `<config dir>/AGENTS.md` and `~/.claude/CLAUDE.md` that exists as
    // the global instructions, and skips an empty file.
    let instructions = str16::trim(&resolved.instructions);
    let instructions = if instructions.is_empty() { String::new() } else { format!("{instructions}\n") };
    write_new(&join(&[&config_dir, INSTRUCTIONS_FILE]), &instructions, 0o600).await?;

    let mut skills = Vec::new();
    for skill in &resolved.skills {
        fs::mkdir(&join(&[&config_dir, "skills"]), MkdirOptions::RECURSIVE.mode(DIR_MODE)).await?;
        let options = CopyEntryOptions { follow_root: true, ..CopyEntryOptions::new(SymlinkPolicy::Skip) };
        copy_entry(&skill.dir, &join(&[&config_dir, "skills", &skill.name]), options).await?;
        skills.push(skill.name.clone());
    }

    // A command OpenCode cannot decode fails the WHOLE server's config load: leave it out instead.
    let mut commands = Vec::new();
    for command in &resolved.commands {
        let text = fs::read_file_to_string(&command.file).await?;
        let checked = parse_markdown_document(&text, FrontmatterYamlOptions::default())
            .and_then(|document| check_command_frontmatter(&document.frontmatter));
        if let Err(error) = checked {
            let (name, reason) = (&command.name, error.message());
            ctx.logger.warn(&format!("OpenCode profile {profile_id}: the command \"{name}\" was left out: {reason}"));
            continue;
        }
        write_new(&join(&[&config_dir, "commands", &format!("{}.md", command.name)]), &text, 0o600).await?;
        commands.push(command.name.clone());
    }

    // Plugins: the profile's files, then Orquester's status plugin under its own name (it wins).
    let plugin_dir = join(&[&config_dir, "plugin"]);
    fs::mkdir(&plugin_dir, MkdirOptions::new().mode(DIR_MODE)).await?;
    let mut taken = HashSet::from([OPENCODE_STATUS_PLUGIN_FILE.to_owned()]);
    let mut plugins = Vec::new();
    for plugin in &resolved.plugins {
        let mut files = Vec::new();
        for file in plugin_files(&plugin.cache_dir).await? {
            if !taken.insert(file.clone()) {
                ctx.logger.warn(&format!(
                    "OpenCode profile {profile_id}: the plugin file \"{file}\" of \"{}\" is already taken; it was left out.",
                    plugin.name
                ));
                continue;
            }
            let dest = join(&[&plugin_dir, &file]);
            fs::copy_file(&join(&[&plugin.cache_dir, &file]), &dest, 0).await?;
            fs::chmod(&dest, 0o600).await?;
            files.push(file);
        }
        plugins.push(OpenCodePreparedPlugin { item_id: plugin.id.clone(), name: plugin.name.clone(), files, extra: Map::new() });
    }
    write_new(&join(&[&plugin_dir, OPENCODE_STATUS_PLUGIN_FILE]), open_code_status_plugin_source(), 0o600).await?;

    // The shadow (refreshed again at every launch): links point outside the dir, so they survive the rename.
    let real_config_home = dirname(&ctx.system_homes.opencode_dir);
    build_xdg_config_shadow(&shadow_options(real_config_home.clone(), join(&[staging, XDG_DIR]))).await?;

    // `$HOME/.opencode`: OPENCODE_TEST_HOME points OpenCode at an empty dir instead, when the CLI is proven to honour it; otherwise a home
    // whose `.opencode` holds config refuses the profile.
    fs::mkdir(&join(&[staging, TEST_HOME_DIR]), MkdirOptions::new().mode(DIR_MODE)).await?;
    let probe = verify_test_home(ctx.cli_bin.as_deref(), join(&[staging, PROBE_DIR])).await;
    let user_home = &ctx.system_homes.home;
    if let Some(reason) = probe.reason() {
        let leaks = opencode_home_config_items(user_home).await;
        if !leaks.is_empty() {
            return Err(Error::new(opencode_home_leak_message(user_home, &leaks, reason)));
        }
    }

    Ok(OpenCodePreparedSection {
        config_dir: CONFIG_DIR.to_owned(),
        xdg_config_home: XDG_DIR.to_owned(),
        real_config_home,
        skills,
        commands,
        mcp_server_names,
        plugins,
        hidden_skills: hidden_skills.iter().map(|&name| name.to_owned()).collect(),
        user_home: Some(user_home.clone()),
        test_home: Some(OpenCodePreparedTestHome {
            dir: TEST_HOME_DIR.to_owned(),
            verified: probe.effective(),
            reason: probe.reason().map(str::to_owned),
            extra: Map::new(),
        }),
        extra: Map::new(),
    })
}

fn shadow_options(real_config_home: String, shadow_dir: String) -> BuildXdgConfigShadowOptions {
    BuildXdgConfigShadowOptions { real_config_home, shadow_dir, exclude: vec!["opencode".to_owned()] }
}

/// TS `opencodePreparer`.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpencodePreparer;

#[async_trait(?Send)]
impl SessionProfilePreparer for OpencodePreparer {
    fn agent(&self) -> SessionProfileAgentId {
        SessionProfileAgentId::Opencode
    }
    fn per_account(&self) -> bool {
        false
    }
    fn version(&self) -> String {
        OPENCODE_PREPARER_VERSION.clone()
    }
    fn inputs(&self, ctx: &SessionProfilePrepareInputsContext) -> Vec<String> {
        CONFIG_FILE_NAMES.iter().map(|name| join(&[&ctx.system_homes.opencode_dir, name.as_str()])).collect()
    }
    async fn prepare(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<PreparedSections> {
        prepare_opencode(ctx).await.map(PreparedSections::Opencode)
    }
}

fn refresh_shadow(real_config_home: String, shadow_dir: String) -> Promise<rt::Result<()>> {
    if let Some(running) = SHADOW_REFRESHES.with_borrow(|refreshes| refreshes.get(&shadow_dir).cloned()) {
        return running;
    }
    let options = shadow_options(real_config_home, shadow_dir.clone());
    let refresh = rt::spawn(async move {
        let built = build_xdg_config_shadow(&options).await;
        SHADOW_REFRESHES.with_borrow_mut(|refreshes| refreshes.remove(&options.shadow_dir));
        built.map(drop)
    });
    if !refresh.is_settled() {
        SHADOW_REFRESHES.with_borrow_mut(|refreshes| refreshes.insert(shadow_dir, refresh.clone()));
    }
    refresh
}

/// The launch contribution (`../launch.rs`): refresh the version's shadow of the real `~/.config` (the launcher env's `XDG_CONFIG_HOME` when it
/// names one: that is the config home a Global server of this launch reads), then name the version's keyed server. An error (→
/// `PROFILE_NOT_READY`) when the shadow cannot be refreshed.
pub async fn opencode_launch_contribution(ctx: &ProfileLaunchContext<OpenCodePreparedSection>) -> rt::Result<ProfileLaunchContribution> {
    let prepared_dir = &ctx.profile.prepared_dir;
    let section = &ctx.manifest_section;
    let shadow_dir = join(&[prepared_dir, &section.xdg_config_home]);
    let config_dir = join(&[prepared_dir, &section.config_dir]);
    let launcher_config_home = ctx.launch_env.get("XDG_CONFIG_HOME").filter(|path| is_absolute(path));
    let real_config_home = launcher_config_home.unwrap_or(&section.real_config_home).clone();
    if !fs::lstat(&join(&[&config_dir, INSTRUCTIONS_FILE])).await.is_ok_and(|info| info.is_file()) {
        // Without it OpenCode would read the user's ~/.claude/CLAUDE.md as the global instructions.
        return Err(Error::new(format!(
            "The prepared OpenCode config's {INSTRUCTIONS_FILE} is missing (an older or damaged preparation); prepare the profile again."
        )));
    }
    let test_home = section.test_home.as_ref();
    if !test_home.is_some_and(|test_home| test_home.verified) {
        let user_home = section.user_home.clone().unwrap_or_else(rt::os::homedir);
        let leaks = opencode_home_config_items(&user_home).await;
        if !leaks.is_empty() {
            let reason = test_home.and_then(|test_home| test_home.reason.as_deref()).unwrap_or("this prepared version predates the check");
            return Err(Error::new(opencode_home_leak_message(&user_home, &leaks, reason)));
        }
    }
    refresh_shadow(real_config_home, shadow_dir.clone()).await?;
    let mut env = IndexMap::from([("XDG_CONFIG_HOME".to_owned(), shadow_dir), ("OPENCODE_CONFIG_DIR".to_owned(), config_dir)]);
    env.extend(OPENCODE_PROFILE_FLAGS.map(|flag| (flag.to_owned(), "1".to_owned())));
    if let Some(test_home) = test_home {
        env.insert(OPENCODE_TEST_HOME_ENV.to_owned(), join(&[prepared_dir, &test_home.dir]));
    }
    Ok(ProfileLaunchContribution {
        server_pool: Some(HostThreadServerPool {
            key: opencode_profile_pool_key(&ctx.profile.profile_id, prepared_dir),
            env: Some(env),
            unset_env: Some(OPENCODE_PROFILE_UNSET.map(str::to_owned).into()),
        }),
        ..Default::default()
    })
}

#[cfg(test)]
#[path = "opencode_isolation_live_test.rs"]
mod opencode_isolation_live_test;
