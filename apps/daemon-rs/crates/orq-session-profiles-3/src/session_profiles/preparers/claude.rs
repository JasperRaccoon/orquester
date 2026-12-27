//! Port of apps/daemon/src/session-profiles/preparers/claude.ts
//!
//! Agent Profiles, Claude's preparer (spec §6.1). Claude keeps the account's `CLAUDE_CONFIG_DIR`; a profile chat differs only in its SDK launch
//! options, so the prepared directory holds just the files those options point at (`manifest/claude.rs` has the section):
//!
//! ```text
//! plugin/                 one generated local plugin with the profile's skills and commands, named after the profile
//! plugins/<itemId>/       a COPY of each enabled Claude plugin's cache dir (the profile's cache changes on edit; a published version must not)
//! plugin-data/<itemId>/   ${CLAUDE_PLUGIN_DATA} of that plugin's lifted MCP servers
//! mcp-servers.json        { mcpServers }: the profile's servers + each copied plugin's own (strictMcpConfig drops plugin MCP, so they are
//!                         lifted here as plugin:<plugin>:<server>, ${CLAUDE_PLUGIN_ROOT} resolved against ctx.prepared_dir). SECRETS: 0600.
//! instructions.md         the profile's instructions (appended to the system prompt)
//! ```
//!
//! The section also carries the profile's hooks in Claude's `settings.hooks` format, the `skills` allow-list (generated plugin ids + each copied
//! plugin's skills and commands + `workflow-authoring` while the Workflow tool is on; absent when built-in skills are shown) and
//! `disableWorkflows`. The project's own skills, the account's runtime settings and the `enabledPlugins` overrides depend on the launch (cwd,
//! account) and are added by the adapter (`agent_host/adapters/claude/profile_launch.rs`).
//!
//! Shared by every account (`per_account: false`) and reads no Global file (`inputs`: none).
use super::{DIR_MODE, grouped_hooks, write_new};
use crate::session_profiles::manifest::PreparedSections;
use crate::session_profiles::preparer::{SessionProfilePrepareContext, SessionProfilePreparer};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_isolation::{ClaudeLocalPluginInput, ClaudePluginCommand, ClaudePluginSkill, generate_claude_local_plugin};
use orq_agent_isolation_1::agent_isolation::claude_names::{
    Doc, claude_plugin_entry_ids, claude_plugin_name_of, mcp_servers_of, read_claude_plugin_manifest, read_json_object,
};
use orq_agent_profile_infra_1::agent_profile::infra::tree::{CopyEntryOptions, SymlinkPolicy, copy_entry};
use orq_api_5::api_pkg::{McpTransport, SessionProfileAgentId};
use orq_api_agent_chat_13::api_pkg::agent_chat::SESSION_TOOLS_SERVER_NAME;
use orq_root_3::session_profiles::resolve::ResolvedMcpServer;
use orq_session_profiles_1::session_profiles::manifest::claude::{ClaudePreparedLocalPlugin, ClaudePreparedPlugin, ClaudePreparedSection};
use rt::fs::{self, MkdirOptions};
use rt::json::{self, Map, Value};
use rt::path::join;
use rt::{num, str16};
use serde_json::json;

/// Bump when the prepared output changes for the same inputs.
const CLAUDE_PREPARER_VERSION: &str = "2";

/// The bundled skill the Workflow tool points at; omitting it makes Claude inline the guide (spec §6.1).
pub const CLAUDE_WORKFLOW_AUTHORING_SKILL: &str = "workflow-authoring";

const LOCAL_PLUGIN_DIR: &str = "plugin";
const PLUGINS_DIR: &str = "plugins";
const PLUGIN_DATA_DIR: &str = "plugin-data";
const MCP_FILE: &str = "mcp-servers.json";
const INSTRUCTIONS_FILE: &str = "instructions.md";

/// The generated plugin's name, the prefix the model sees on the profile's skills and commands (`developer:review`): the profile name as a slug,
/// `profile` when nothing is left of it, and never the name of one of the profile's own plugins.
fn claude_local_plugin_name(profile_name: &str, taken: &[ClaudePreparedPlugin]) -> String {
    let slug = rt::re!(r"[^a-z0-9._-]+", "g").replace(&profile_name.to_lowercase(), "-");
    let slug = rt::re!(r"^[-._]+|[-._]+$", "g").replace(&slug, "");
    let slug = str16::slice(&slug, 0, 48);
    let base = if rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").test(&slug) { &*slug } else { "profile" };
    let mut name = base.to_owned();
    let mut n = 2;
    while taken.iter().any(|plugin| plugin.name == name) {
        name = format!("{base}-{n}");
        n += 1;
    }
    name
}

/// A profile MCP server as Claude's `--mcp-config` entry (SDK `McpServerConfig` shape).
fn claude_mcp_definition(server: &ResolvedMcpServer) -> Map<String, Value> {
    let mut entry = Map::new();
    entry.insert("type".into(), server.transport.as_str().into());
    if server.transport == McpTransport::Stdio {
        entry.insert("command".into(), server.command.clone().unwrap_or_default().into());
        entry.insert("args".into(), server.args.clone().unwrap_or_default().into());
        entry.insert("env".into(), json::to_value(&server.env));
        if let Some(cwd) = json::non_empty(server.cwd.as_deref()) {
            entry.insert("cwd".into(), cwd.into());
        }
    } else {
        entry.insert("url".into(), server.url.clone().unwrap_or_default().into());
        if !server.headers.is_empty() {
            entry.insert("headers".into(), json::to_value(&server.headers));
        }
    }
    let timeout = server.advanced.get("timeout").map_or(f64::NAN, num::number_value);
    if timeout.is_finite() && timeout > 0.0 {
        entry.insert("timeout".into(), json::number(num::round(timeout)));
    }
    entry
}

/// Every string inside `value` with `${NAME}` replaced for each `vars` entry.
fn substitute(value: Value, vars: &[(&str, String)]) -> Value {
    match value {
        Value::String(text) => {
            let known = |name: &str| vars.iter().find(|(var, _)| *var == name).map(|(_, path)| path.as_str());
            rt::re!(r"\$\{([A-Z_]+)\}", "g").replace_with(&text, |m| known(m.str(1)).unwrap_or(m.text()).to_owned()).into()
        }
        Value::Array(entries) => entries.into_iter().map(|entry| substitute(entry, vars)).collect(),
        Value::Object(entries) => entries.into_iter().map(|(key, entry)| (key, substitute(entry, vars))).collect(),
        value => value,
    }
}

/// A copied plugin's own MCP servers: `.mcp.json` and `plugin.json` `mcpServers` (a map or file paths).
async fn plugin_mcp_servers(root: &str, manifest: &Doc) -> IndexMap<String, Doc> {
    let mut servers = mcp_servers_of(read_json_object(&join(&[root, ".mcp.json"]), None).await.as_ref());
    let files = match manifest.get("mcpServers") {
        Some(Value::Object(declared)) => {
            servers.extend(mcp_servers_of(Some(declared)));
            &[]
        }
        Some(Value::Array(files)) => files.as_slice(),
        Some(file) => std::slice::from_ref(file),
        None => &[],
    };
    for file in files.iter().filter_map(Value::as_str) {
        if file.starts_with('/') || file.split('/').any(|part| part == "..") {
            continue;
        }
        servers.extend(mcp_servers_of(read_json_object(&join(&[root, file]), None).await.as_ref()));
    }
    servers
}

async fn prepare_claude(ctx: &SessionProfilePrepareContext) -> rt::Result<ClaudePreparedSection> {
    let resolved = &ctx.resolved;
    let staging = &ctx.staging_dir;
    let mut allowlist = Vec::new();
    let mut mcp_servers = Map::new();

    for server in &resolved.mcp_servers {
        if server.name == SESSION_TOOLS_SERVER_NAME {
            let (profile_id, name) = (&resolved.profile_id, &server.name);
            ctx.logger.warn(&format!("Claude profile {profile_id}: the MCP server name \"{name}\" is Orquester's own; it was left out."));
            continue;
        }
        mcp_servers.insert(server.name.clone(), claude_mcp_definition(server).into());
    }

    // The profile's Claude plugins, copied whole: a version dir must not change under a running chat.
    let mut plugins = Vec::new();
    for plugin in &resolved.plugins {
        let dest = join(&[staging, PLUGINS_DIR, &plugin.id]);
        fs::mkdir(&join(&[staging, PLUGINS_DIR]), MkdirOptions::RECURSIVE.mode(DIR_MODE)).await?;
        let options = CopyEntryOptions { follow_root: true, ..CopyEntryOptions::new(SymlinkPolicy::Preserve) };
        copy_entry(&plugin.cache_dir, &dest, options).await?;
        let manifest = read_claude_plugin_manifest(&dest).await;
        // The name the CLI loads the copy under (its manifest's, else its directory's: the item id), which the session and the composer list it
        // under too. One the CLI refuses loads nothing.
        let loaded_as = claude_plugin_name_of(Some(&manifest), &plugin.id);
        if let Some(name) = &loaded_as {
            allowlist.extend(claude_plugin_entry_ids(&dest, name, Some(&manifest)).await);
        }
        let name = loaded_as.unwrap_or_else(|| plugin.id.clone());
        plugins.push(ClaudePreparedPlugin {
            item_id: plugin.id.clone(),
            name: name.clone(),
            path: format!("{PLUGINS_DIR}/{}", plugin.id),
            extra: Map::new(),
        });
        let lifted = plugin_mcp_servers(&dest, &manifest).await;
        if !lifted.is_empty() {
            fs::mkdir(&join(&[staging, PLUGIN_DATA_DIR, &plugin.id]), MkdirOptions::RECURSIVE.mode(DIR_MODE)).await?;
            let vars = [
                ("CLAUDE_PLUGIN_ROOT", join(&[&ctx.prepared_dir, PLUGINS_DIR, &plugin.id])),
                ("CLAUDE_PLUGIN_DATA", join(&[&ctx.prepared_dir, PLUGIN_DATA_DIR, &plugin.id])),
            ];
            for (server, def) in lifted {
                mcp_servers.entry(format!("plugin:{name}:{server}")).or_insert_with(|| substitute(def.into(), &vars));
            }
        }
    }

    let mut local_plugin = None;
    if !resolved.skills.is_empty() || !resolved.commands.is_empty() {
        let name = claude_local_plugin_name(&resolved.name, &plugins);
        let commands = resolved.commands.clone().into_iter().map(async |command| {
            let markdown = fs::read_file_to_string(&command.file).await?;
            Ok(ClaudePluginCommand { name: command.name, markdown })
        });
        let generated = generate_claude_local_plugin(&ClaudeLocalPluginInput {
            dir: join(&[staging, LOCAL_PLUGIN_DIR]),
            name: name.clone(),
            description: Some(format!("Skills and commands of the Agent Profile \"{}\" (generated by Orquester).", resolved.name)),
            skills: resolved.skills.iter().map(|skill| ClaudePluginSkill { name: skill.name.clone(), source_dir: skill.dir.clone() }).collect(),
            commands: rt::promise::all(commands).await?,
        })
        .await?;
        local_plugin = Some(ClaudePreparedLocalPlugin { path: LOCAL_PLUGIN_DIR.to_owned(), name, extra: Map::new() });
        allowlist.splice(0..0, generated.allowlist);
    }

    let mcp_server_names: Vec<String> = json::keys(&mcp_servers).into_iter().map(str::to_owned).collect();
    let has_mcp = !mcp_server_names.is_empty();
    if has_mcp {
        let text = format!("{}\n", json::stringify_pretty(&json!({ "mcpServers": mcp_servers }), 2));
        write_new(&join(&[staging, MCP_FILE]), &text, 0o600).await?;
    }
    let instructions = str16::trim(&resolved.instructions);
    if !instructions.is_empty() {
        write_new(&join(&[staging, INSTRUCTIONS_FILE]), &format!("{instructions}\n"), 0o600).await?;
    }

    let workflow_on = resolved.settings.claude_workflow_tool;
    let skills = resolved.settings.hide_builtin_skills.then(|| {
        allowlist.extend(workflow_on.then(|| CLAUDE_WORKFLOW_AUTHORING_SKILL.to_owned()));
        allowlist.into_iter().collect::<IndexSet<_>>().into_iter().collect()
    });

    Ok(ClaudePreparedSection {
        local_plugin,
        plugins,
        mcp_config: has_mcp.then(|| MCP_FILE.to_owned()),
        mcp_server_names,
        hooks: grouped_hooks(&resolved.hooks),
        instructions_file: (!instructions.is_empty()).then(|| INSTRUCTIONS_FILE.to_owned()),
        skills,
        disable_workflows: !workflow_on,
        // Only written when set, so every other profile's section (and its fingerprint) is unchanged.
        disable_builtin_tools: (resolved.settings.claude_builtin_tools == Some(false)).then_some(true),
        extra: Map::new(),
    })
}

/// TS `claudePreparer`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClaudePreparer;

#[async_trait(?Send)]
impl SessionProfilePreparer for ClaudePreparer {
    fn agent(&self) -> SessionProfileAgentId {
        SessionProfileAgentId::Claude
    }
    fn per_account(&self) -> bool {
        false
    }
    fn version(&self) -> String {
        CLAUDE_PREPARER_VERSION.to_owned()
    }
    async fn prepare(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<PreparedSections> {
        prepare_claude(ctx).await.map(PreparedSections::Claude)
    }
}
