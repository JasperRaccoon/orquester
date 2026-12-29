//! Port of apps/daemon/src/session-profiles/resolve.ts
//!
//! Agent Profiles, what one agent gets from a profile: the input every per-agent preparer consumes
//! ([`ResolvedAgentProfile`]).
//!
//! Pure: `store.read_source(profile_id)` does the reading (and holds the secret values); [`resolve_for_agent`] only filters and
//! shapes. An item is in the result when it is enabled, readable, its scope includes the agent, and the agent can express it. An
//! enabled, in-scope item that cannot be used is listed in `skipped` with the reason (the lifecycle logs it): never silently
//! dropped, and it never blocks the other items or agents.
//!
//! Commands are NOT converted here: Codex ships them as skills, and that is the Codex preparer's job.
//!
//! The result carries REAL secret values (MCP env/headers): never log it (its `Debug` text included), never return it from a route,
//! never put it in argv.
use indexmap::{IndexMap, IndexSet};
use super::layout::profile_layout;
use orq_api_5::api_pkg::{
    AGENT_PROFILE_AGENT_LABELS, MCP_TRANSPORTS, McpTransport, PROFILE_HOOK_EVENTS, SESSION_PROFILE_AGENTS, SESSION_PROFILE_DEFAULT_SETTINGS,
    SESSION_PROFILE_KNOWLEDGE_COLLECTION_ID_PATTERN, SessionProfileAgentId, SessionProfileAgentScope, SessionProfileItemKind, SessionProfileSettings,
    session_profile_scope_problem,
};
use orq_config_3::config_pkg::{
    SessionProfileItemEntry, SessionProfileItemRecord, SessionProfileItemRecordBody, SessionProfileItemRecordKind, SessionProfileItemSecrets, SessionProfileMcpRecord, SessionProfileMcpTransport, SessionProfileScopeRecord, SessionProfileSettingsRecord,
};
use rt::json::{Map, Value};
use serde::{Deserialize, Serialize};

/// A profile as `store.read_source` reads it for resolving, WITH secret values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionProfileSource {
    pub profile_id: String,
    pub revision: String,
    pub name: String,
    /// The profile's source directory (see `layout.rs`).
    pub dir: String,
    pub settings: SessionProfileSettingsRecord,
    /// Set when Orquester owns the profile (`manifest.managed`): only then do daemon-internal settings apply.
    pub managed: Option<String>,
    /// `""` when the profile has none.
    pub instructions: String,
    pub items: Vec<SessionProfileItemEntry>,
    /// By item id.
    pub secrets: IndexMap<String, SessionProfileItemSecrets>,
    /// Items whose content is not on disk: a skill without `SKILL.md`, a command file, an empty plugin cache.
    pub missing_content: IndexSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSkill {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The skill's source directory: copy its contents to `<target>/<name>/`.
    pub dir: String,
    pub skill_file: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedCommand {
    pub id: String,
    /// `review`, or `git/pr` (one folder level).
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The command's markdown (frontmatter + body).
    pub file: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedMcpServer {
    pub id: String,
    pub name: String,
    pub transport: McpTransport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// REAL values.
    pub env: IndexMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// REAL values.
    pub headers: IndexMap<String, String>,
    /// Per-agent, non-secret extras as the editor stored them (`MCP_ADVANCED_FIELDS`); map what the agent knows.
    pub advanced: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedHook {
    pub id: String,
    pub name: String,
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_sec: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPlugin {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The plugin's files in the profile's own cache.
    pub cache_dir: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSkippedItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub reason: String,
}

/// [`ResolvedAgentProfile::settings`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAgentSettings {
    pub hide_builtin_skills: bool,
    pub claude_workflow_tool: bool,
    /// Absent = on; `false` only on a managed profile (no wire setting).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_builtin_tools: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAgentProfile {
    pub profile_id: String,
    pub revision: String,
    pub name: String,
    pub agent: SessionProfileAgentId,
    pub settings: ResolvedAgentSettings,
    /// `""` when the profile has none.
    pub instructions: String,
    pub skills: Vec<ResolvedSkill>,
    pub commands: Vec<ResolvedCommand>,
    pub mcp_servers: Vec<ResolvedMcpServer>,
    pub hooks: Vec<ResolvedHook>,
    pub plugins: Vec<ResolvedPlugin>,
    /// Enabled, in-scope items left out for this agent, and why.
    pub skipped: Vec<ResolvedSkippedItem>,
}

/// The profile's settings with every default filled in. The record keeps values raw (a newer build's shape survives a
/// rewrite); one that does not read is the default here.
pub fn resolve_session_profile_settings(record: Option<&SessionProfileSettingsRecord>) -> SessionProfileSettings {
    let defaults = &*SESSION_PROFILE_DEFAULT_SETTINGS;
    let mut hide_builtin_skills = defaults.hide_builtin_skills.clone();
    let per_agent = record.and_then(|record| record.hide_builtin_skills.as_ref());
    for agent in SESSION_PROFILE_AGENTS {
        if let Some(value) = per_agent.and_then(|values| values.get(agent.as_str())).and_then(Value::as_bool) {
            hide_builtin_skills.insert(*agent, value);
        }
    }
    let workflow = record.and_then(|record| record.claude_workflow_tool.as_ref()).and_then(Value::as_bool);
    SessionProfileSettings {
        hide_builtin_skills,
        claude_workflow_tool: workflow.unwrap_or(defaults.claude_workflow_tool),
        knowledge_collections: knowledge_collections_of(record),
        knowledge_graphs: knowledge_graphs_of(record),
    }
}

fn ids_of(raw: Option<&Value>) -> Option<Vec<String>> {
    let raw = raw?;
    let ids = raw.as_array().into_iter().flatten().filter_map(Value::as_str).filter(|id| SESSION_PROFILE_KNOWLEDGE_COLLECTION_ID_PATTERN.test(id));
    Some(ids.map(str::to_owned).collect::<IndexSet<_>>().into_iter().collect())
}

/// Knowledge Graph: the collection ids a profile ticks, as stored; `None` when it never set them (none ticked). A value this build
/// cannot read counts as none ticked (fail closed: the chat sees no collection); non-id entries in a list are skipped. Ids of
/// deleted collections are kept (the caller ignores what no longer exists).
pub fn knowledge_collections_of(record: Option<&SessionProfileSettingsRecord>) -> Option<Vec<String>> {
    ids_of(record?.knowledge_collections.as_ref())
}

/// Knowledge Graph: the graph ids a profile selects whole, as stored; `None` when it never set them. Read like
/// [`knowledge_collections_of`]: a value this build cannot read counts as none (fail closed), non-id entries are skipped, ids of
/// deleted graphs are kept.
pub fn knowledge_graphs_of(record: Option<&SessionProfileSettingsRecord>) -> Option<Vec<String>> {
    ids_of(record?.knowledge_graphs.as_ref())
}

/// A stored scope as the wire shows it: unknown agent ids (a newer build's) are left out. `None` when nothing known is left: the
/// item applies to no agent this build has.
pub fn wire_scope(scope: &SessionProfileScopeRecord) -> Option<SessionProfileAgentScope> {
    let SessionProfileScopeRecord::Agents(ids) = scope else { return Some(SessionProfileAgentScope::All) };
    let known: Vec<_> = ids.iter().filter_map(|id| SessionProfileAgentId::from_name(id)).collect();
    (!known.is_empty()).then_some(SessionProfileAgentScope::Agents(known))
}

/// Why `agent` cannot load `record` even though it is in scope, or `None` when it can: an invalid scope for the kind (a hook or
/// plugin for "all"), an MCP transport the agent lacks, a hook event the agent does not fire.
pub fn item_unsupported_reason(record: &SessionProfileItemRecord, agent: SessionProfileAgentId) -> Option<String> {
    // Judged on the agents this build knows: a newer build's agent id in the list is ignored.
    let scope = rt::json::to_value(&wire_scope(&record.agents));
    if let Some(problem) = session_profile_scope_problem(item_kind(record.kind()), &scope) {
        return Some(problem);
    }
    match &record.body {
        SessionProfileItemRecordBody::Mcp { mcp } if !MCP_TRANSPORTS[agent].contains(&mcp_transport(mcp.transport)) => {
            Some(format!("{} has no {} MCP transport.", AGENT_PROFILE_AGENT_LABELS[agent], mcp.transport))
        }
        SessionProfileItemRecordBody::Hook { hook } if !PROFILE_HOOK_EVENTS[agent].contains(&hook.event.as_str()) => {
            Some(format!("{} has no \"{}\" hook event.", AGENT_PROFILE_AGENT_LABELS[agent], hook.event))
        }
        _ => None,
    }
}

fn in_scope(record: &SessionProfileItemRecord, agent: SessionProfileAgentId) -> bool {
    match &record.agents {
        SessionProfileScopeRecord::All => true,
        SessionProfileScopeRecord::Agents(ids) => ids.iter().any(|id| id == agent.as_str()),
    }
}

/// The wire's name of a stored server's transport.
pub fn mcp_transport(transport: SessionProfileMcpTransport) -> McpTransport {
    match transport {
        SessionProfileMcpTransport::Stdio => McpTransport::Stdio,
        SessionProfileMcpTransport::Http => McpTransport::Http,
        SessionProfileMcpTransport::Sse => McpTransport::Sse,
    }
}

/// The wire's name of a stored record's kind.
pub fn item_kind(kind: SessionProfileItemRecordKind) -> SessionProfileItemKind {
    match kind {
        SessionProfileItemRecordKind::Skill => SessionProfileItemKind::Skill,
        SessionProfileItemRecordKind::Command => SessionProfileItemKind::Command,
        SessionProfileItemRecordKind::Mcp => SessionProfileItemKind::Mcp,
        SessionProfileItemRecordKind::Hook => SessionProfileItemKind::Hook,
        SessionProfileItemRecordKind::Plugin => SessionProfileItemKind::Plugin,
    }
}

/// Picks `keys` out of `values`; the first missing key when one has no value.
fn pick_secrets(keys: Option<&[String]>, values: Option<&IndexMap<String, String>>) -> Result<IndexMap<String, String>, String> {
    let pick = |key: &String| values.and_then(|values| values.get(key)).map(|value| (key.clone(), value.clone())).ok_or_else(|| key.clone());
    keys.unwrap_or_default().iter().map(pick).collect()
}

/// The env and header keys of an MCP item that have no stored value.
pub fn missing_secret_keys(mcp: &SessionProfileMcpRecord, secrets: Option<&SessionProfileItemSecrets>) -> Vec<String> {
    let without = |keys: &Option<Vec<String>>, values: Option<&IndexMap<String, String>>| -> Vec<String> {
        keys.iter().flatten().filter(|key| values.is_none_or(|values| !values.contains_key(*key))).cloned().collect()
    };
    let mut missing = without(&mcp.env_keys, secrets.and_then(|secrets| secrets.env.as_ref()));
    missing.extend(without(&mcp.header_keys, secrets.and_then(|secrets| secrets.headers.as_ref())));
    missing
}

/// [`ResolvedAgentProfile`] of `source` for `agent` (see the module header).
pub fn resolve_for_agent(source: &SessionProfileSource, agent: SessionProfileAgentId) -> ResolvedAgentProfile {
    let layout = profile_layout(&source.dir);
    let settings = resolve_session_profile_settings(Some(&source.settings));
    // Daemon-internal, honoured on a managed profile only (a user profile never loses its tools).
    let managed = source.managed.as_ref().is_some_and(|managed| !managed.is_empty());
    let tools_off = managed && source.settings.claude_builtin_tools == Some(Value::Bool(false));
    let mut resolved = ResolvedAgentProfile {
        profile_id: source.profile_id.clone(),
        revision: source.revision.clone(),
        name: source.name.clone(),
        agent,
        settings: ResolvedAgentSettings {
            hide_builtin_skills: settings.hide_builtin_skills.get(&agent).copied().unwrap_or_default(),
            claude_workflow_tool: settings.claude_workflow_tool,
            claude_builtin_tools: tools_off.then_some(false),
        },
        instructions: source.instructions.clone(),
        ..ResolvedAgentProfile::default()
    };

    for entry in &source.items {
        let record = match entry {
            SessionProfileItemEntry::Ok { record } => record,
            SessionProfileItemEntry::Unreadable { error, id, .. } => {
                let item_id = id.clone().filter(|id| !id.is_empty());
                resolved.skipped.push(ResolvedSkippedItem { item_id, reason: format!("The item could not be read: {error}"), ..ResolvedSkippedItem::default() });
                continue;
            }
        };
        if !record.enabled || !in_scope(record, agent) {
            continue;
        }
        let (id, name) = (record.id.clone(), record.name.clone());
        let skipped =
            |reason: String| ResolvedSkippedItem { item_id: Some(record.id.clone()), kind: Some(record.kind().to_string()), name: Some(record.name.clone()), reason };
        if let Some(unsupported) = item_unsupported_reason(record, agent) {
            resolved.skipped.push(skipped(unsupported));
            continue;
        }
        if source.missing_content.contains(&record.id) {
            let plugin = record.kind() == SessionProfileItemRecordKind::Plugin;
            let reason = if plugin { "Its files are not in the profile's plugin cache." } else { "Its file is missing from the profile." };
            resolved.skipped.push(skipped(reason.to_owned()));
            continue;
        }
        let description = record.description.clone().filter(|description| !description.is_empty());
        match &record.body {
            SessionProfileItemRecordBody::Skill => {
                resolved.skills.push(ResolvedSkill { id, name, description, dir: layout.skill_dir(&record.id), skill_file: layout.skill_file(&record.id) });
            }
            SessionProfileItemRecordBody::Command => {
                resolved.commands.push(ResolvedCommand { id, name, description, file: layout.command_file(&record.id) });
            }
            SessionProfileItemRecordBody::Mcp { mcp } => {
                let secrets = source.secrets.get(&record.id);
                let env = pick_secrets(mcp.env_keys.as_deref(), secrets.and_then(|secrets| secrets.env.as_ref()));
                let headers = pick_secrets(mcp.header_keys.as_deref(), secrets.and_then(|secrets| secrets.headers.as_ref()));
                let (env, headers) = match (env, headers) {
                    (Ok(env), Ok(headers)) => (env, headers),
                    (Err(missing), _) | (_, Err(missing)) => {
                        resolved.skipped.push(skipped(format!("The value of {missing} is missing; enter it again.")));
                        continue;
                    }
                };
                resolved.mcp_servers.push(ResolvedMcpServer {
                    id,
                    name,
                    transport: mcp_transport(mcp.transport),
                    command: mcp.command.clone(),
                    args: mcp.args.clone(),
                    cwd: mcp.cwd.clone(),
                    env,
                    url: mcp.url.clone(),
                    headers,
                    advanced: mcp.advanced.clone().unwrap_or_default(),
                });
            }
            SessionProfileItemRecordBody::Hook { hook } => resolved.hooks.push(ResolvedHook {
                id,
                name,
                event: hook.event.clone(),
                matcher: hook.matcher.clone(),
                command: hook.command.clone(),
                timeout_sec: hook.timeout_sec,
            }),
            SessionProfileItemRecordBody::Plugin { plugin } => resolved.plugins.push(ResolvedPlugin {
                id,
                name,
                marketplace: plugin.marketplace.clone(),
                version: plugin.version.clone(),
                cache_dir: layout.plugin_cache_dir(&record.id),
            }),
        }
    }
    resolved
}

#[cfg(test)]
#[path = "resolve_test.rs"]
mod resolve_test;
